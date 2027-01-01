// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! NVN texture resolution, layer views, image views and sampler states.
//! The submitter holds g_rmu throughout lookup. An occupied cache slot owns
//! one retain. Results are borrowed from that slot until the caller unlocks.
//! Newly created texture/sampler objects transfer their +1 to the cache.

use core::{
    ffi::{c_char, c_void},
    mem::{MaybeUninit, offset_of, size_of},
    ptr::null_mut,
    sync::atomic::{
        AtomicI32, AtomicPtr, AtomicU32, AtomicU64,
        Ordering::{Acquire, Relaxed, SeqCst},
    },
};

type Id = *mut c_void;
const NIL: Id = null_mut();
const D2: usize = 2;
const ARRAY: usize = 3;
const MS: usize = 4;
const CUBE: usize = 5;
const CUBES: usize = 6;
const D3: usize = 7;
const BUFFER: usize = 9;
const FLOAT: i32 = 0;
const UINT: i32 = 1;
const SINT: i32 = 2;
const PFV: usize = 16;
const IDENTITY: [u8; 4] = [2, 3, 4, 5];

#[repr(C)]
struct Texture {
    magic: u32,
    target: i32,
    format: i32,
    flags: i32,
    samples: i32,
    width: u32,
    height: u32,
    depth: u32,
    levels: u32,
    layout: [MaybeUninit<u8>; 9],
    bits: u8,
    swizzle: u16,
    size: usize,
    tile: [MaybeUninit<u8>; 32],
    mem: usize,
    pool: Id,
    offset: i64,
    package: [MaybeUninit<u8>; 8],
    serial: u64,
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
    layers: u16,
    swizzle: [u8; 4],
    reserved: MaybeUninit<u16>,
}
impl View {
    const LEVELS: u8 = 1;
    const LAYERS: u8 = 2;
    const FORMAT: u8 = 4;
    const TARGET: u8 = 8;
    const SWIZZLE: u8 = 16;
    const DEPTH: u8 = 32;
    fn has(self, bit: u8) -> bool {
        self.flags & bit != 0
    }
}
#[repr(C)]
struct Entry {
    ok: i32,
    packaged: i32,
    view: Id,
    family: Id,
    span: Id,
    rid: u64,
    geometry: u64,
    serial: u64,
    dirty: u64,
    generation: u64,
    pixel: u32,
    used: u32,
    kind: u8,
    levels: u8,
    writable: u8,
    tex: Texture,
    params: View,
    has_view: i32,
    buffer_root: Id,
    view_id: u64,
    stamp: u64,
    layers: [Id; 5],
    sources: [Id; 5],
    layer_ids: [u64; 5],
    alternate: Id,
    alternate_source: Id,
    alternate_id: u64,
    alternate_type: u8,
    image: Id,
    image_source: Id,
    image_id: u64,
    rows_links: [MaybeUninit<u8>; 64],
    retired: i32,
    gone: i32,
    transient_submission: u64,
    texture_type: u8,
    sparse: u8,
    evicted: u8,
    transient: u8,
    in_pool: u8,
    stand: Id,
    tail: [MaybeUninit<u8>; 56],
    used_submission: u64,
}
#[repr(C)]
#[derive(Default)]
struct Key {
    pixel: u32,
    level: u32,
    levels: u32,
    slice: u32,
    slices: u32,
    kind: u8,
    channels: [u8; 4],
    pad: [u8; 3],
}
const _: () = {
    assert!(size_of::<Texture>() == 128 && offset_of!(Texture, swizzle) == 46);
    assert!(size_of::<View>() == 16 && offset_of!(View, swizzle) == 10);
    assert!(size_of::<Key>() == 28 && size_of::<Entry>() == 600);
    assert!(offset_of!(Entry, tex) == 88 && offset_of!(Entry, stamp) == 256);
    assert!(offset_of!(Entry, layers) == 264 && offset_of!(Entry, alternate) == 384);
    assert!(offset_of!(Entry, image) == 416 && offset_of!(Entry, retired) == 504);
    assert!(offset_of!(Entry, stand) == 528 && offset_of!(Entry, used_submission) == 592);
};

// Static driver variables remain in their original storage for reset and
// teardown. Opaque Objective-C ivars and locks stay behind typed callbacks.
#[repr(C)]
struct Api {
    device: *const Id,
    lock: *mut u32,
    textures: *const *mut Entry,
    count: *const i32,
    tex_capacity: *const AtomicI32,
    samp_capacity: *const AtomicI32,
    red: *const AtomicI32,
    tex_oob: *mut u64,
    samp_oob: *mut u64,
    walking: *const i32,
    now: *const u32,
    submission: *const u64,
    retired: *mut u64,
    synced: *const u64,
    stand_done: *mut u64,
    transient: *mut *mut i32,
    n_transient: *mut usize,
    cap_transient: *mut usize,
    any_transient: *mut i32,
    pending: *mut i32,
    n_pending: *mut i32,
    floor: *mut i32,
    zero_u_rid: *const u64,
    dummy_ids: *const [u64; 4],
    epoch: unsafe extern "C" fn() -> u64,
    resolve: unsafe extern "C" fn(*const Entry) -> Id,
    stamp: unsafe extern "C" fn(*mut Entry, Id),
    defer: unsafe extern "C" fn(Id),
    upgrade: unsafe extern "C" fn(*const Texture, Id, usize) -> Id,
    shift: unsafe extern "C" fn(*const Texture, Id) -> u32,
    lookup: unsafe extern "C" fn(Id, *const Key, u64, *mut Id) -> Id,
    insert: unsafe extern "C" fn(Id, Id, *const Key, Id, Id) -> i32,
    owned: unsafe extern "C" fn(*const Texture) -> i32,
    grow: unsafe extern "C" fn(Id, usize, *const c_char) -> Id,
    family: unsafe extern "C" fn(Id, *mut u64) -> Id,
    drop_stand: unsafe extern "C" fn(*mut Entry),
    dummy: unsafe extern "C" fn(i32, i32) -> Id,
    replay: unsafe extern "C" fn(*const Texture) -> Id,
    latch: unsafe extern "C" fn(usize, usize),
    atomic64: unsafe extern "C" fn() -> i32,
    alignment: unsafe extern "C" fn(usize) -> usize,
    usage: unsafe extern "C" fn(usize) -> usize,
    get: unsafe extern "C" fn(Id, *const Key) -> Id,
    put: unsafe extern "C" fn(Id, Id, *const Key, Id),
    zero: unsafe extern "C" fn() -> Id,
    zero_u: unsafe extern "C" fn() -> Id,
    target: unsafe extern "C" fn(i32, i32) -> usize,
    buffer_format: unsafe extern "C" fn(usize, i32) -> usize,
    origin: *const AtomicI32,
    queue_origin: *mut i32,
    frame: *const AtomicU64,
    log_want: unsafe extern "C" fn() -> i32,
    pool_log: *mut u32,
    pool_log_count: *mut u32,
    seen: unsafe extern "C" fn(i32, i32) -> i32,
}
unsafe extern "C" {
    static feo_texture_api: Api;
    static g_ser_gen: AtomicU64;
    fn own_self_notes() -> u64;
    fn own_treg_hold(object: Id, delta: i32);
    fn nvn_dirty_now() -> u64;
    fn nvn_dirty_span_gen(span: Id) -> u64;
    fn nvn_dirty_since_span(span: *const c_void, addr: usize, len: usize, stamp: u64) -> i32;
    fn nvn_fmt_to_mtl(format: i32, pixel: *mut u32, channels: *mut u8) -> i32;
    fn tex_from_storage(tex: *const c_void) -> i32;
    fn tex_need_pfv(base: usize, view: usize) -> i32;
    fn pf_srgb_linear(pixel: usize) -> usize;
    fn mtl_pf_bytes(pixel: usize) -> usize;
    fn os_unfair_lock_lock(lock: *mut u32);
    fn os_unfair_lock_unlock(lock: *mut u32);
    fn dm_log(format: *const c_char, ...);
    fn objc_getClass(name: *const c_char) -> Id;
    fn objc_msgSend();
    fn sel_registerName(name: *const c_char) -> Id;
    fn objc_retain(obj: Id) -> Id;
    fn objc_release(obj: Id);
}
macro_rules! log {
    ($format:literal $(,$arg:expr)* $(,)?) => {
        dm_log(concat!("[dm] [nvn-mtl] ",$format,"\0").as_ptr().cast() $(,$arg)*)
    };
}
macro_rules! warn {
    ($key:literal, $format:literal $(,$arg:expr)* $(,)?) => {
        if (*feo_texture_api.red.add($key)).fetch_add(1,Relaxed) == 0 {
            dm_log(concat!("[dm] [nvn-mtl] [RED] ",$format,"\0").as_ptr().cast() $(,$arg)*);
        }
    };
}
macro_rules! once {
    ($format:literal $(,$arg:expr)* $(,)?) => {{
        static LOGGED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
        if !LOGGED.load(Relaxed) && !LOGGED.swap(true,Relaxed) {
            log!($format $(,$arg)*);
        }
    }};
}
// One selector per call site, registered only on the first use. On arm64
// each Objective-C message requires the concrete ABI of its arguments.
macro_rules! send {
    ($obj:expr,$sel:literal $(,$ty:ty => $arg:expr)*; $result:ty) => {{
        static SELECTOR: AtomicPtr<c_void> = AtomicPtr::new(NIL);
        let mut selector = SELECTOR.load(Relaxed);
        if selector.is_null() {
            selector = sel_registerName($sel.as_ptr());
            SELECTOR.store(selector,Relaxed);
        }
        let call: unsafe extern "C" fn(Id,Id $(,$ty)*) -> $result =
            core::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        call($obj,selector $(,$arg)*)
    }};
}
struct Owned(Id);
impl Drop for Owned {
    fn drop(&mut self) {
        unsafe {
            objc_release(self.0);
        }
    }
}
impl Owned {
    unsafe fn borrow(object: Id) -> Self {
        unsafe { Self(objc_retain(object)) }
    }
    fn transfer(self) -> Id {
        let value = self.0;
        core::mem::forget(self);
        value
    }
}
unsafe fn retire(slot: &mut Id) {
    unsafe {
        if !slot.is_null() {
            (feo_texture_api.defer)(*slot);
            objc_release(*slot);
            *slot = NIL;
        }
    }
}

const WORDS: usize = 32768;
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_texture_forget(
    id: i32,
    clear: i32,
    done: *mut u32,
    todo: *mut u32,
    typed: *mut u32,
    gpu: *mut AtomicU32,
) {
    if id as usize >= WORDS * 32 {
        return;
    }
    let index = id as usize / 32;
    let mask = !(1u32 << (id & 31));
    unsafe {
        // Retyping preserves the untyped read mark. Emptying the ID does not.
        if clear != 0 {
            *done.add(index) &= mask;
            *todo.add(index) &= mask;
        }
        for section in 0..10 {
            let offset = section * WORDS + index;
            *typed.add(offset) &= mask;
            if !gpu.is_null() {
                (*gpu.add(offset)).fetch_and(mask, SeqCst);
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_texture_warm(
    frame: u64,
    frames: u64,
    streak: *mut u64,
    last: *mut u64,
    cooldown: *mut u64,
    until: *const AtomicU64,
) {
    unsafe {
        // Limit consecutive extensions after startup. Continuous streaming
        // otherwise forces a shader read-marking pass every frame.
        if frame > 60 {
            if frame < *cooldown {
                return;
            }
            let next = (*last).wrapping_add(1);
            if frame == next {
                *streak = (*streak).wrapping_add(1);
                if *streak >= 2 {
                    *cooldown = frame.wrapping_add(6);
                    *streak = 0;
                    return;
                }
            } else if frame > next {
                *streak = 0;
            }
            *last = frame;
        }
        let goal = frame.wrapping_add(frames);
        if goal > (*until).load(Relaxed) {
            (*until).fetch_max(goal, Relaxed);
        }
    }
}

impl Default for View {
    fn default() -> Self {
        // The device's unset descriptor is the all-zero value.
        unsafe { core::mem::zeroed() }
    }
}

fn channels(
    mut source: [u8; 4],
    mut mapping: [u8; 4],
    in_place: bool,
    pixel: &mut u32,
    base: usize,
) -> [u8; 4] {
    // Uploads have already swapped packed red/blue channels. Direct guest
    // storage still needs that permutation. Keep constant zero/one channels.
    if !in_place {
        for (value, identity) in source.iter_mut().zip(IDENTITY) {
            if *value >= 2 {
                *value = identity;
            }
        }
    }
    // Metal cannot cast a depth texture to its R-only colour equivalent.
    if matches!((base, *pixel), (252, 55) | (250, 20)) {
        *pixel = base as u32;
        source[1..].copy_from_slice(&[0, 0, 1]);
    }
    for (value, identity) in mapping.iter_mut().zip(IDENTITY) {
        if *value > 5 {
            *value = identity;
        }
        if *value >= 2 {
            *value = source[*value as usize - 2];
        }
    }
    mapping
}

#[unsafe(no_mangle)]
unsafe extern "C" fn treg_swizzle(
    entry: *const Entry,
    base: usize,
    in_place: i32,
    sw: *mut [u8; 4],
    pixel: *mut u32,
) -> i32 {
    unsafe {
        let r = &*entry;
        let mut source = [0; 4];
        *pixel = 0;
        if r.has_view == 0
            || !r.params.has(View::FORMAT)
            || nvn_fmt_to_mtl(r.params.format.into(), pixel, source.as_mut_ptr()) == 0
            || *pixel == 0
        {
            nvn_fmt_to_mtl(r.tex.format, null_mut(), source.as_mut_ptr());
        }
        let mapping = if r.has_view != 0 && r.params.has(View::SWIZZLE) {
            r.params.swizzle
        } else if r.tex.bits & 1 != 0 {
            core::array::from_fn(|i| ((r.tex.swizzle >> (3 * i)) & 7) as u8)
        } else {
            IDENTITY
        };
        *sw = channels(source, mapping, in_place != 0, &mut *pixel, base);
        i32::from(*sw != IDENTITY)
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Range {
    start: usize,
    len: usize,
}
fn mip_range(view: View, shift: usize, n: usize) -> Result<Range, usize> {
    let start = if view.has(View::LEVELS) {
        view.level as usize
    } else {
        0
    };
    let total = shift + n;
    if start >= total {
        return Err(start);
    }
    let count = if view.has(View::LEVELS) && view.levels != 0 {
        (view.levels as usize).min(total - start)
    } else {
        total - start
    };
    // Missing high-detail levels in a sparse allocation sample its first
    // mapped mip, even if the entire requested range is above that mip.
    let first = start.max(shift);
    Ok(Range {
        start: first - shift,
        len: (start + count).saturating_sub(first).max(1),
    })
}
fn face_count(kind: usize, length: usize) -> usize {
    match kind {
        D3 => 1,
        CUBE | CUBES => length * 6,
        _ => length,
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LayerError {
    Past(usize),
    Empty(usize),
}
#[derive(Debug)]
struct Layers {
    kind: usize,
    slices: Range,
    // Preserve the pre-clipping guest extents for the one-time diagnostics.
    cubes: Option<(Range, bool)>,
    cut: Option<usize>,
}
fn layer_range(
    view: View,
    have: usize,
    mut kind: usize,
    total: usize,
) -> Result<Layers, LayerError> {
    let explicit = have != D3 && view.has(View::LAYERS);
    let mut start = if explicit { view.layer as usize } else { 0 };
    if start >= total {
        return Err(LayerError::Past(start));
    }
    let mut len = if explicit && view.layers != 0 {
        view.layers as usize
    } else {
        total - start
    };
    if matches!(kind, D2 | MS) {
        len = 1;
    }
    // NVN can describe cube ranges in cubes. Metal counts individual faces.
    let mut cubes = None;
    if matches!(kind, CUBE | CUBES) && !len.is_multiple_of(6) {
        let fits = (start + len) * 6 <= total;
        cubes = Some((Range { start, len }, fits));
        if fits {
            start *= 6;
            len *= 6;
        } else {
            kind = ARRAY;
        }
    }
    let mut cut = None;
    if have != D3 {
        if len > total - start {
            cut = Some(len);
            len = total - start;
            if matches!(kind, CUBE | CUBES) {
                len -= len % 6;
            }
            if len == 0 {
                return Err(LayerError::Empty(start));
            }
        }
        if kind == CUBE {
            len = len.min(6);
        }
    }
    Ok(Layers {
        kind,
        slices: Range { start, len },
        cubes,
        cut,
    })
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Swizzle([u8; 4]);
#[derive(Clone, Copy)]
struct Root {
    texture: Id,
    level: usize,
    slice: usize,
}
impl Root {
    // Always build from the resident allocation. A view of a view does not
    // necessarily inherit residency in a Metal argument table.
    unsafe fn resolve(mut texture: Id, mut level: usize, mut slice: usize) -> Self {
        unsafe {
            loop {
                let parent = send!(texture,c"parentTexture"; Id);
                if parent.is_null() {
                    return Self {
                        texture,
                        level,
                        slice,
                    };
                }
                level += send!(texture,c"parentRelativeLevel";usize);
                slice += send!(texture,c"parentRelativeSlice";usize);
                texture = parent;
            }
        }
    }
    unsafe fn make(
        self,
        pixel: usize,
        kind: usize,
        levels: usize,
        slices: usize,
        swizzle: Option<Swizzle>,
    ) -> Id {
        let mips = Range {
            start: self.level,
            len: levels,
        };
        let faces = Range {
            start: self.slice,
            len: slices,
        };
        unsafe {
            if let Some(channels) = swizzle {
                send!(self.texture,c"newTextureViewWithPixelFormat:textureType:levels:slices:swizzle:",
                    usize=>pixel,usize=>kind,Range=>mips,Range=>faces,Swizzle=>channels;Id)
            } else {
                send!(self.texture,c"newTextureViewWithPixelFormat:textureType:levels:slices:",
                    usize=>pixel,usize=>kind,Range=>mips,Range=>faces;Id)
            }
        }
    }
}

// Keys for the registration cache are relative to the resolved base;
// Metal's view creation call wants absolute offsets into the root allocation.
unsafe fn registration_view(tid: i32, entry: *mut Entry, base: &mut Owned) -> Option<Owned> {
    unsafe {
        let api = &feo_texture_api;
        let tex = &raw const (*entry).tex;
        let view = if (*entry).has_view != 0 {
            (*entry).params
        } else {
            View::default()
        };
        let base_pixel = send!(base.0,c"pixelFormat";usize);
        let direct = !send!(base.0,c"buffer";Id).is_null();
        let mut key = Key::default();
        let mut swizzle = treg_swizzle(
            entry,
            base_pixel,
            direct.into(),
            &mut key.channels,
            &mut key.pixel,
        ) != 0;
        let stencil = if view.has(View::DEPTH) {
            view.flags >> 6 == 1
        } else {
            (*tex).bits & 2 != 0
        };
        if stencil && base_pixel != 260 {
            warn!(
                200,
                "stencil-mode texture view of Metal format %lu (texture ID %d): no stencil-only view, depth is read",
                base_pixel,
                tid
            );
        }
        if stencil && base_pixel == 260 {
            key.pixel = 261;
            for c in &mut key.channels {
                *c = (*c).min(2);
            }
            swizzle = true;
        }
        if !swizzle && !view.has(View::FORMAT | View::LEVELS | View::LAYERS | View::TARGET) {
            return Some(Owned::borrow(base.0));
        }
        if key.pixel == 0 {
            key.pixel = base_pixel as u32;
        }
        let pixel = key.pixel as usize;
        if view.has(View::FORMAT) {
            if (0x41..=0x50).contains(&(*tex).format) && !(0x41..=0x50).contains(&view.format) {
                warn!(
                    86,
                    "Metal cannot create the raw-block view of a compressed texture (NVN format %#x → view %#x): treated as an empty slot",
                    (*tex).format,
                    u32::from(view.format)
                );
                return None;
            }
            if tex_need_pfv(base_pixel, pixel) != 0 && send!(base.0,c"usage";usize) & PFV == 0 {
                *base = Owned::borrow((api.upgrade)(tex, base.0, pixel));
            }
        }
        let shift = (api.shift)(tex, base.0) as usize;
        let n = send!(base.0,c"mipmapLevelCount";usize);
        let mips = match mip_range(view, shift, n) {
            Ok(range) => range,
            Err(start) => {
                warn!(
                    109,
                    "texture view id %d starts at mip %lu beyond %lu levels",
                    tid,
                    start,
                    n + shift
                );
                return None;
            }
        };
        let have = send!(base.0,c"textureType";usize);
        let total = face_count(have, send!(base.0,c"arrayLength";usize));
        let target = if view.has(View::TARGET) {
            i32::from(view.target)
        } else {
            (*tex).target
        };
        let kind = (api.target)(target, have as i32);
        let layers = match layer_range(view, have, kind, total) {
            Ok(layers) => layers,
            Err(LayerError::Past(start)) => {
                warn!(
                    207,
                    "texture view id %d starts at layer %lu past the %lu of its texture: an empty slot",
                    tid,
                    start,
                    total
                );
                return None;
            }
            Err(LayerError::Empty(start)) => {
                warn!(
                    207,
                    "texture view id %d has no usable layers from %lu of %lu (type %lu): an empty slot",
                    tid,
                    start,
                    total,
                    kind
                );
                return None;
            }
        };
        if let Some((range, fits)) = layers.cubes {
            if fits {
                once!(
                    "[nvn-mtl] cube texture view of %u + %u layers (texture ID %d, %lu faces): counted in cubes, as the hardware does",
                    range.start as u32,
                    range.len as u32,
                    tid,
                    total
                );
            } else {
                warn!(
                    110,
                    "cube texture view of %u + %u layers past the %lu faces of texture ID %d: read as a 2D array",
                    range.start as u32,
                    range.len as u32,
                    total,
                    tid
                );
            }
        }
        if let Some(old) = layers.cut {
            once!(
                "texture view of layers %lu + %lu past the %lu of texture ID %d: cut to %lu",
                layers.slices.start,
                old,
                total,
                tid,
                layers.slices.len
            );
        }
        key.kind = layers.kind as u8;
        key.level = mips.start as u32;
        key.levels = mips.len as u32;
        key.slice = layers.slices.start as u32;
        key.slices = layers.slices.len as u32;
        let mut package = NIL;
        let cached = (api.lookup)(base.0, &key, (*tex).serial, &mut package);
        if !cached.is_null() {
            return Some(Owned::borrow(cached));
        }
        let package = Owned::borrow(package);
        let root = Root::resolve(base.0, mips.start, layers.slices.start);
        let result = root.make(
            pixel,
            layers.kind,
            mips.len,
            layers.slices.len,
            swizzle.then_some(Swizzle(key.channels)),
        );
        if result.is_null() {
            warn!(11, "cannot create texture view id %d", tid);
            return Some(Owned::borrow(base.0));
        }
        (api.insert)(base.0, (*tex).pool, &key, result, package.0);
        Some(Owned(result))
    }
}

// Take generations *before* resolving a texture. A write racing resolution
// must make the next lookup fail its cache probe.
struct Snapshot {
    span: Id,
    epoch: u64,
    dirty: u64,
    generation: u64,
    synced: u64,
    own: u64,
}
impl Snapshot {
    unsafe fn read(span: Id) -> Self {
        unsafe {
            Self {
                span,
                epoch: (feo_texture_api.epoch)(),
                dirty: nvn_dirty_now(),
                generation: nvn_dirty_span_gen(span),
                synced: *feo_texture_api.synced,
                own: own_self_notes(),
            }
        }
    }
    unsafe fn fresh(&self, r: &mut Entry) -> bool {
        if r.view.is_null() || r.serial != self.epoch {
            return false;
        }
        if r.packaged == 0 {
            return true;
        }
        if self.span.is_null() {
            return r.dirty == self.dirty;
        }
        if r.generation == self.generation {
            return true;
        }
        if unsafe { nvn_dirty_since_span(self.span, r.tex.mem, r.tex.size, r.stamp) } != 0 {
            return false;
        }
        r.dirty = self.dirty;
        r.generation = self.generation;
        true
    }
    unsafe fn latch(&self, p: *mut Entry) -> u64 {
        // An upgrade may have changed only our own serial. Flush those
        // notifications for every sharing ID. A concurrent writer or retired
        // view requires a fresh lookup instead.
        unsafe {
            if g_ser_gen.load(Acquire) == self.synced {
                return self.epoch;
            }
            let own = own_self_notes();
            if own == self.own || (!(*p).view.is_null() && (*p).retired != 0) {
                return 0;
            }
            let epoch = (feo_texture_api.epoch)();
            if (*feo_texture_api.synced).wrapping_sub(self.synced) == own.wrapping_sub(self.own) {
                epoch
            } else {
                0
            }
        }
    }
    unsafe fn finish(&self, p: *mut Entry, base: Id, serial: u64) {
        unsafe {
            (*p).serial = serial;
            (*p).dirty = self.dirty;
            (feo_texture_api.stamp)(p, base);
            let r = &mut *p;
            r.generation = if r.span.is_null() {
                0
            } else if r.span == self.span {
                self.generation
            } else {
                let generation = nvn_dirty_span_gen(r.span);
                if nvn_dirty_since_span(r.span, r.tex.mem, r.tex.size, r.stamp) == 0 {
                    generation
                } else {
                    0
                }
            };
        }
    }
}

unsafe fn matches_base(view: Id, base: Id) -> bool {
    // A missing base and a root view both have a nil parent. Do not let
    // equality of two nils resurrect a resource that has lost residency.
    if base.is_null() {
        return false;
    }
    if view == base {
        return true;
    }
    unsafe {
        let parent = send!(view,c"parentTexture";Id);
        if parent == base {
            return true;
        }
        !parent.is_null()
            && send!(base,c"parentTexture";Id) == parent
            && send!(base,c"parentRelativeLevel";usize) == 0
            && send!(base,c"parentRelativeSlice";usize) == 0
    }
}

unsafe fn clear_cached(p: *mut Entry) {
    unsafe {
        let r = &mut *p;
        if !r.buffer_root.is_null() {
            own_treg_hold(r.buffer_root, -1);
            r.buffer_root = NIL;
        }
        retire(&mut r.view);
        r.family = NIL;
        r.span = NIL;
        r.rid = 0;
        r.geometry = 0;
        r.generation = 0;
        r.pixel = 0;
        r.kind = 0;
        r.levels = 0;
        r.writable = 0;
    }
}

unsafe fn track_retired(p: *mut Entry, tid: i32) {
    unsafe {
        let api = &feo_texture_api;
        if (*p).transient == 0 {
            let n = *api.n_transient;
            if n == *api.cap_transient {
                let cap = if n == 0 { 64 } else { n * 2 };
                *api.cap_transient = cap;
                *api.transient = (api.grow)(
                    (*api.transient).cast(),
                    cap * size_of::<i32>(),
                    c"the transient texture registrations".as_ptr(),
                )
                .cast();
            }
            (*api.transient).add(n).write(tid);
            *api.n_transient = n + 1;
            (*p).transient = 1;
        }
        if (api.owned)(&raw const (*p).tex) == 0 {
            (*p).transient_submission = *api.submission;
            *api.any_transient = 1;
        } else {
            (*p).transient_submission = 0;
        }
    }
}
unsafe fn publish(p: *mut Entry, view: Owned) {
    unsafe {
        let v = view.transfer();
        (*p).view = v;
        (*p).rid = send!(v,c"gpuResourceID";u64);
        (*p).kind = send!(v,c"textureType";usize) as u8;
        (*p).levels = send!(v,c"mipmapLevelCount";usize) as u8;
        (*p).pixel = send!(v,c"pixelFormat";usize) as u32;
        (*p).writable = if send!(v,c"usage";usize) & 2 != 0 {
            1
        } else {
            (send!(send!(v,c"parentTexture";Id),c"usage";usize) & 2) as u8
        };
        if (*p).tex.target == 10 {
            let root = Root::resolve(v, 0, 0);
            (*p).buffer_root = root.texture;
            own_treg_hold(root.texture, 1);
        }
        let mut geometry = 0;
        (*p).family = (feo_texture_api.family)(v, &mut geometry);
        (*p).geometry = if (*p).family.is_null() { 0 } else { geometry };
    }
}
unsafe fn increment(counter: *mut u64) -> u64 {
    unsafe {
        let old = *counter;
        *counter = old.wrapping_add(1);
        old
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn tex_by_id_ref(tid: i32) -> Id {
    unsafe {
        let api = &feo_texture_api;
        let limit = (*api.tex_capacity).load(SeqCst);
        if limit != 0 && tid >= limit {
            if increment(api.tex_oob) == 0 {
                log!(
                    "texture ID %d outside the pool (capacity %d) treated as an empty slot: reads 0",
                    tid,
                    limit
                );
            }
            return NIL;
        }
        if tid < 0 || tid >= *api.count || (*(*api.textures).add(tid as usize)).ok == 0 {
            if tid == 0xfffff {
                if increment(api.tex_oob) == 0 {
                    log!(
                        "texture ID %d (all-ones sentinel) not registered: treated as an empty slot: reads 0",
                        tid
                    );
                }
            } else {
                warn!(10, "texture ID %d not registered", tid);
            }
            return NIL;
        }
        let p = (*api.textures).add(tid as usize);
        if *api.walking == 0 {
            (*p).used = *api.now;
            if (*p).retired != 0 {
                (*p).used_submission = *api.submission;
                *api.retired = *api.submission;
            }
        }
        let snapshot = Snapshot::read((*p).span);
        if snapshot.fresh(&mut *p) {
            return (*p).view;
        }
        let old = Owned::borrow((*p).view);
        let mut base = Owned::borrow((api.resolve)(p));
        let keep = !old.0.is_null() && matches_base(old.0, base.0);
        if !old.0.is_null() && !keep {
            clear_cached(p);
        }
        drop(old);
        (*p).packaged =
            i32::from((*p).gone == 0 && tex_from_storage((&raw const (*p).tex).cast()) != 0);
        if keep {
            snapshot.finish(p, base.0, snapshot.latch(p));
            return (*p).view;
        }
        if base.0.is_null() {
            if (*p).gone != 0 {
                static N: AtomicU64 = AtomicU64::new(0);
                let n = N.fetch_add(1, Relaxed);
                if n < 4 {
                    let t = &(*p).tex;
                    log!(
                        "texture ID %d read after its memory pool was finalized ser=%llu %ux%u format %#x: treated as an empty slot (%llu so far)",
                        tid,
                        t.serial,
                        t.width,
                        t.height,
                        t.format,
                        n + 1
                    );
                }
            }
            return NIL;
        }
        let Some(view) = registration_view(tid, p, &mut base) else {
            return NIL;
        };
        let serial = snapshot.latch(p);
        if (*p).retired != 0 {
            track_retired(p, tid);
        }
        publish(p, view);
        snapshot.finish(p, base.0, serial);
        if *api.walking == 0 {
            (*p).evicted = 0;
        }
        if !(*p).stand.is_null() {
            (api.drop_stand)(p);
            increment(api.stand_done);
        }
        (*p).view
    }
}

// Maxwell treats these four types as layers. Only complete six-face groups
// can be represented by a Metal cube or cube array.
fn bridge(have: usize, length: usize, want: usize) -> usize {
    let n = match have {
        D2 => 1,
        ARRAY | CUBE | CUBES => face_count(have, length),
        _ => 0,
    };
    match want {
        D2 if n > 0 => 1,
        ARRAY => n,
        CUBE if n >= 6 => 6,
        CUBES => n / 6 * 6,
        _ => 0,
    }
}
#[unsafe(no_mangle)]
extern "C" fn pool_lk(kind: i32) -> i32 {
    match kind as usize {
        D2 => 0,
        ARRAY => 1,
        CUBE => 2,
        CUBES => 3,
        _ => -1,
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn fit_layers(texture: Id, want: usize) -> usize {
    unsafe {
        let have = send!(texture,c"textureType";usize);
        let length = if matches!(have, ARRAY | CUBE | CUBES) {
            send!(texture,c"arrayLength";usize)
        } else {
            0
        };
        bridge(have, length, want)
    }
}
fn fallback(have: usize, length: usize, want: usize) -> bool {
    match want {
        CUBE | CUBES => matches!(have, D2 | D3) || (have == ARRAY && length < 6),
        D3 => matches!(have, D2 | ARRAY),
        D2 | ARRAY => have == D3,
        _ => false,
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn tex_fit_dummy_kind(t: Id, want: usize, allow_buffer: i32) -> i32 {
    unsafe {
        let have = send!(t,c"textureType";usize);
        if have == want || (have == BUFFER && want == D2 && allow_buffer != 0) {
            return 0;
        }
        if have == BUFFER || want == BUFFER {
            return 1;
        }
        let length = if have == ARRAY {
            send!(t,c"arrayLength";usize)
        } else {
            0
        };
        fallback(have, length, want).into()
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn tex_fit_view(tid: i32, t: Id, want: usize, rid: *mut u64) -> Id {
    unsafe {
        let api = &feo_texture_api;
        let n = fit_layers(t, want);
        if n == 0 || tid < 0 || tid >= *api.count {
            return NIL;
        }
        let r = &mut *(*api.textures).add(tid as usize);
        if !r.alternate.is_null() && r.alternate_source == t && r.alternate_type == want as u8 {
            *rid = r.alternate_id;
            return r.alternate;
        }
        if !r.alternate.is_null() {
            retire(&mut r.alternate);
            r.alternate_source = NIL;
            r.alternate_id = 0;
        }
        let root = Root::resolve(t, 0, 0);
        let v = root.make(
            send!(t,c"pixelFormat";usize),
            want,
            send!(t,c"mipmapLevelCount";usize),
            n,
            Some(send!(t,c"swizzle";Swizzle)),
        );
        if v.is_null() {
            warn!(
                77,
                "cannot create a type-compatible texture view: %lu → %lu (texture ID %d)",
                send!(t,c"textureType";usize),
                want,
                tid
            );
            return NIL;
        }
        r.alternate = v;
        r.alternate_source = t;
        r.alternate_type = want as u8;
        r.alternate_id = send!(v,c"gpuResourceID";u64);
        *rid = r.alternate_id;
        v
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn tex_fit(tid: i32, t: Id, want: usize, dpf: i32, rid: *mut u64) -> Id {
    unsafe {
        let v = tex_fit_view(tid, t, want, rid);
        if !v.is_null() {
            return v;
        }
        let have = send!(t,c"textureType";usize);
        let length = if have == ARRAY {
            send!(t,c"arrayLength";usize)
        } else {
            0
        };
        if !fallback(have, length, want) {
            return NIL;
        }
        match want {
            CUBE | CUBES => {
                let name = if have == D3 { c"3D" } else { c"2D" };
                once!(
                    "cube binding fallback: texture ID %d has a %s descriptor; zero cube bound (the shader may leave this input unused)",
                    tid,
                    name.as_ptr()
                );
            }
            D3 => {
                let name = if have == D2 { c"2D" } else { c"a 2D array" };
                once!(
                    "3D binding fallback: texture ID %d is %s %lux%lu (Metal format %lu); zero 3D texture bound",
                    tid,
                    name.as_ptr(),
                    send!(t,c"width";usize),
                    send!(t,c"height";usize),
                    send!(t,c"pixelFormat";usize)
                );
            }
            _ => {
                let name = if want == D2 { c"2D" } else { c"2D array" };
                once!(
                    "%s binding fallback: texture ID %d is 3D %lux%lux%lu (Metal format %lu); zero %s bound (the shader may leave this input unused)",
                    name.as_ptr(),
                    tid,
                    send!(t,c"width";usize),
                    send!(t,c"height";usize),
                    send!(t,c"depth";usize),
                    send!(t,c"pixelFormat";usize),
                    name.as_ptr()
                );
            }
        }
        let zero = (feo_texture_api.dummy)(want as i32, dpf);
        *rid = if zero.is_null() {
            0
        } else {
            (*feo_texture_api.dummy_ids.add(want % 10))[dpf as usize & 3]
        };
        zero
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn pool_fit(tid: i32, t: Id, dtt: i32) -> u64 {
    unsafe {
        let api = &feo_texture_api;
        let slot = pool_lk(dtt);
        if tid < 0 || tid >= *api.count || t.is_null() || slot < 0 {
            return 0;
        }
        let k = slot as usize;
        let r = &mut *(*api.textures).add(tid as usize);
        let root = Root::resolve(t, 0, 0);
        let old = r.layers[k];
        let n = send!(t,c"mipmapLevelCount";usize);
        let pixel = send!(t,c"pixelFormat";usize);
        // A table may outlive this walk, so each table type has its own
        // retained view. A changed descriptor can still cover the same data.
        if !old.is_null() {
            if r.sources[k] == root.texture
                && send!(old,c"parentRelativeLevel";usize) == root.level
                && send!(old,c"parentRelativeSlice";usize) == root.slice
                && send!(old,c"mipmapLevelCount";usize) == n
                && send!(old,c"pixelFormat";usize) == pixel
            {
                return r.layer_ids[k];
            }
            retire(&mut r.layers[k]);
            r.sources[k] = NIL;
            r.layer_ids[k] = 0;
        }
        let want = dtt as usize;
        let layers = fit_layers(t, want);
        if layers == 0
            || (matches!(want, CUBE | CUBES) && send!(t,c"width";usize) != send!(t,c"height";usize))
        {
            return 0;
        }
        let v = root.make(pixel, want, n, layers, Some(send!(t,c"swizzle";Swizzle)));
        if v.is_null() {
            warn!(
                169,
                "texture pool table: cannot create a type-compatible texture view: %lu → %d (texture ID %d)",
                send!(t,c"textureType";usize),
                dtt,
                tid
            );
            return 0;
        }
        r.layers[k] = v;
        r.sources[k] = root.texture;
        r.layer_ids[k] = send!(v,c"gpuResourceID";u64);
        r.layer_ids[k]
    }
}

#[unsafe(no_mangle)]
extern "C" fn feo_texture_class(pixel: usize) -> i32 {
    match pixel as i32 {
        13 | 23 | 33 | 53 | 63 | 73 | 91 | 103 | 113 | 123 => UINT,
        14 | 24 | 34 | 54 | 64 | 74 | 104 | 114 | 124 => SINT,
        _ => FLOAT,
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn img_needs_class_view_pf(kind: usize, pixel: usize, dpf: i32) -> i32 {
    if dpf == FLOAT {
        i32::from(kind == BUFFER && unsafe { (feo_texture_api.buffer_format)(pixel, dpf) } != pixel)
    } else {
        i32::from(feo_texture_class(pixel) != dpf)
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn img_atomic_pf(dpf: i32, atom: i32) -> usize {
    match atom {
        2 if unsafe { (feo_texture_api.atomic64)() != 0 } => 103,
        1 if dpf == SINT => 54,
        1 => 53,
        _ => 0,
    }
}

// An image requiring a new class on a compressed allocation must wait
// until the next pass. A texture upgrade can require an intervening copy.
unsafe fn schedule_upgrade(tid: i32) {
    unsafe {
        let api = &feo_texture_api;
        let count = *api.n_pending as usize;
        if count < 16 && !core::slice::from_raw_parts(api.pending, count).contains(&tid) {
            api.pending.add(count).write(tid);
            *api.n_pending += 1;
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_texture_upgrade() {
    unsafe {
        let api = &feo_texture_api;
        os_unfair_lock_lock(api.lock);
        for i in 0..*api.n_pending as usize {
            let tid = *api.pending.add(i);
            if tid < 0 || tid >= *api.count {
                continue;
            }
            let p = (*api.textures).add(tid as usize);
            if (*p).ok == 0 || (*p).gone != 0 {
                continue;
            }
            let tex = &raw const (*p).tex;
            let texture = Owned::borrow((api.replay)(tex));
            let parent = send!(texture.0,c"parentTexture";Id);
            let base = if parent.is_null() { texture.0 } else { parent };
            if !base.is_null() && send!(base,c"usage";usize) & PFV == 0 {
                (api.latch)(
                    send!(base,c"pixelFormat";usize),
                    send!(base,c"textureType";usize),
                );
                (api.upgrade)(tex, base, 53);
            }
        }
        *api.n_pending = 0;
        os_unfair_lock_unlock(api.lock);
    }
}

// A buffer view requiring atomic access must itself have atomic usage.
// Metal does not add it to views of a non-atomic base, so share the exact
// backing buffer, offset and row pitch in a sibling texture.
#[unsafe(no_mangle)]
unsafe extern "C" fn tbuf_format_view(base: Id, pixel: usize) -> Id {
    unsafe {
        let api = &feo_texture_api;
        let buf = send!(base,c"buffer";Id);
        if buf.is_null() || send!(base,c"textureType";usize) != BUFFER || pixel == 0 {
            return NIL;
        }
        let width = mtl_pf_bytes(send!(base,c"pixelFormat";usize));
        if width == 0 || width != mtl_pf_bytes(pixel) {
            return NIL;
        }
        let align = (api.alignment)(pixel);
        let offset = send!(base,c"bufferOffset";usize);
        let row = send!(base,c"bufferBytesPerRow";usize);
        if align == 0
            || !offset.is_multiple_of(align)
            || !row.is_multiple_of(align)
            || offset.wrapping_add(row) > send!(buf,c"length";usize)
        {
            return NIL;
        }
        let descriptor = send!(objc_getClass(c"MTLTextureDescriptor".as_ptr()),
            c"textureBufferDescriptorWithPixelFormat:width:resourceOptions:usage:",
            usize=>pixel,usize=>send!(base,c"width";usize),usize=>send!(buf,c"resourceOptions";usize),
            usize=>(api.usage)(pixel);Id);
        send!(buf,c"newTextureWithDescriptor:offset:bytesPerRow:",Id=>descriptor,usize=>offset,usize=>row;Id)
    }
}

fn typed_pixel(bytes: usize, dpf: i32) -> usize {
    let unsigned = match bytes {
        1 => 13,
        2 => 23,
        4 => 53,
        8 => 103,
        16 => 123,
        _ => return 0,
    };
    unsigned + usize::from(dpf != UINT)
}
unsafe fn image_pixel(
    pixel: usize,
    have: usize,
    want: usize,
    dpf: i32,
    atom: i32,
    class: bool,
) -> usize {
    unsafe {
        let bytes = mtl_pf_bytes(pixel);
        if atom != 0 && want == BUFFER && have == BUFFER {
            let atomic = img_atomic_pf(dpf, atom);
            if atomic != 0 && mtl_pf_bytes(atomic) == bytes {
                return atomic;
            }
        }
        if !class {
            // Image loads and stores operate on raw bits, without the sRGB
            // transfer function used by a sampler.
            let linear = pf_srgb_linear(pixel);
            if linear == 0 { pixel } else { linear }
        } else if dpf == FLOAT {
            (feo_texture_api.buffer_format)(pixel, dpf)
        } else {
            typed_pixel(bytes, dpf)
        }
    }
}
impl Entry {
    unsafe fn cached_image(&mut self, t: Id, pixel: usize, want: usize, rid: *mut u64) -> bool {
        unsafe {
            if self.image.is_null() {
                return false;
            }
            if self.image_source == t
                && send!(self.image,c"pixelFormat";usize) == pixel
                && send!(self.image,c"textureType";usize) == want
            {
                *rid = self.image_id;
                return true;
            }
            retire(&mut self.image);
            self.image_source = NIL;
            self.image_id = 0;
            false
        }
    }
    unsafe fn cache_image(&mut self, t: Id, view: Id, rid: *mut u64) -> Id {
        unsafe {
            self.image = view;
            self.image_source = t;
            self.image_id = send!(view,c"gpuResourceID";u64);
            *rid = self.image_id;
            view
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn img_fit_for(
    tid: i32,
    t: Id,
    dpf: i32,
    want: usize,
    atom: i32,
    rid: *mut u64,
) -> Id {
    unsafe {
        let api = &feo_texture_api;
        let source = send!(t,c"pixelFormat";usize);
        let have = send!(t,c"textureType";usize);
        let class = img_needs_class_view_pf(have, source, dpf) != 0;
        let name = match dpf {
            FLOAT => c"float",
            UINT => c"uint",
            _ => c"int",
        };
        let pixel = image_pixel(source, have, want, dpf, atom, class);
        if pixel == 0 || tid < 0 || tid >= *api.count {
            warn!(
                106,
                "image read as %s in the shader, texture of Metal format %lu (texture ID %d): no view of that class, bound as is (reads undefined)",
                name.as_ptr(),
                source,
                tid
            );
            return NIL;
        }
        let length = send!(t,c"arrayLength";usize);
        let slices = if have == want {
            face_count(have, length)
        } else {
            bridge(have, length, want)
        };
        if slices == 0 {
            warn!(
                157,
                "image slot declared as Metal type %lu holds texture ID %d of type %lu (Metal format %lu, %lux%lu): no view bridges them, bound as is (its accesses are undefined, its stores lost)",
                want,
                tid,
                have,
                source,
                send!(t,c"width";usize),
                send!(t,c"height";usize)
            );
            return NIL;
        }
        let root = Root::resolve(t, 0, 0);
        if class && send!(root.texture,c"usage";usize) & PFV == 0 {
            schedule_upgrade(tid);
            return NIL;
        }
        let r = &mut *(*api.textures).add(tid as usize);
        if r.cached_image(t, pixel, want, rid) {
            return r.image;
        }
        let levels = send!(t,c"mipmapLevelCount";usize);
        // Swizzles remove write usage on Metal. The image binding's key
        // must describe the unswizzled allocation even for a sampled view.
        let key = Key {
            pixel: pixel as u32,
            kind: want as u8,
            level: root.level as u32,
            levels: levels as u32,
            slice: root.slice as u32,
            slices: slices as u32,
            channels: IDENTITY,
            pad: [0; 3],
        };
        let mut v = (api.get)(root.texture, &key);
        if v.is_null() {
            v = if want == BUFFER
                && send!(root.texture,c"textureType";usize) == BUFFER
                && !send!(root.texture,c"buffer";Id).is_null()
                && (matches!(pixel, 53 | 54) || (pixel == 103 && (api.atomic64)() != 0))
            {
                tbuf_format_view(root.texture, pixel)
            } else {
                root.make(pixel, want, levels, slices, None)
            };
            if v.is_null() {
                let label = if class { name } else { c"unchanged" };
                warn!(
                    107,
                    "cannot create the image view of class %s, Metal type %lu (texture ID %d, Metal format %lu, type %lu)",
                    label.as_ptr(),
                    want,
                    tid,
                    source,
                    have
                );
                return NIL;
            }
            (api.put)(root.texture, r.tex.pool, &key, v);
        } else {
            objc_retain(v);
        }
        if class {
            once!(
                "image read in another class than its texture: first case texture ID %d Metal format %lu → %lu",
                tid,
                source,
                pixel
            );
        }
        if have != want {
            once!(
                "image slot of another type than its texture: first case texture ID %d, Metal type %lu → %lu, %lu layers",
                tid,
                have,
                want,
                slices
            );
        }
        if !class && pixel != source {
            once!(
                "sRGB texture bound as an image: loaded and stored raw through a view of its linear format, first case texture ID %d Metal format %lu → %lu",
                tid,
                source,
                pixel
            );
        }
        r.cache_image(t, v, rid)
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn tex_float_fit(tid: i32, t: Id, rid: *mut u64) -> Id {
    unsafe {
        let api = &feo_texture_api;
        let source = send!(t,c"pixelFormat";usize);
        let pixel = (api.buffer_format)(source, FLOAT);
        if pixel == source || tid < 0 || tid >= *api.count {
            return NIL;
        }
        let have = send!(t,c"textureType";usize);
        if have == BUFFER {
            return NIL;
        }
        let parent = send!(t,c"parentTexture";Id);
        let base = if parent.is_null() { t } else { parent };
        if send!(base,c"usage";usize) & PFV == 0 {
            schedule_upgrade(tid);
            return NIL;
        }
        let r = &mut *(*api.textures).add(tid as usize);
        if r.cached_image(t, pixel, have, rid) {
            return r.image;
        }
        let root = Root {
            texture: base,
            level: if parent.is_null() {
                0
            } else {
                send!(t,c"parentRelativeLevel";usize)
            },
            slice: if parent.is_null() {
                0
            } else {
                send!(t,c"parentRelativeSlice";usize)
            },
        };
        let count = face_count(have, send!(t,c"arrayLength";usize));
        let v = root.make(
            pixel,
            have,
            send!(t,c"mipmapLevelCount";usize),
            count,
            Some(send!(t,c"swizzle";Swizzle)),
        );
        if v.is_null() {
            warn!(
                199,
                "cannot create the float view of an integer texture (texture ID %d, Metal format %lu)",
                tid,
                source
            );
            return NIL;
        }
        once!(
            "integer texture sampled as float: first case texture ID %d Metal format %lu read through format %lu",
            tid,
            source,
            pixel
        );
        r.cache_image(t, v, rid)
    }
}

// Ordered as in the shared sampler registry. The cache owns each state
// independently, including the game's anisotropy and custom-border twins.
#[derive(Clone, Copy, Debug, Default)]
#[repr(C)]
struct Sampler {
    min: u8,
    mag: u8,
    wrap: [u8; 3],
    compare: u8,
    function: u8,
    reduction: u8,
    low: f32,
    high: f32,
    bias: f32,
    anisotropy: f32,
    border: [f32; 4],
}
#[repr(C)]
struct Variant {
    states: *mut *mut Id,
    ids: *mut *mut u64,
}
#[repr(C)]
struct Samplers {
    params: *const *const Sampler,
    valid: *const *const u8,
    occupied: *const *const u64,
    words: *const i32,
    count: *const i32,
    weights: *mut *mut [f32; 4],
    variants: [Variant; 6],
    border: *const AtomicI32,
    open: *const AtomicU64,
    committed: *const AtomicU64,
}
const _: () = assert!(size_of::<Sampler>() == 40 && offset_of!(Sampler, border) == 24);
unsafe extern "C" {
    static feo_samplers: Samplers;
    fn nvn_border(
        color: *const f32,
        wrap: *const u8,
        reduction: i32,
        nearest: *mut i32,
        twin: *mut i32,
        weights: *mut f32,
    ) -> i32;
    fn nvn_aniso_floor(
        min: i32,
        mag: i32,
        cmp: i32,
        reduction: i32,
        low: f32,
        high: f32,
        aniso: f32,
        floor: i32,
    ) -> f32;
    fn nvn_aniso_env(value: *const c_char) -> i32;
    fn getenv(name: *const c_char) -> *mut c_char;
}
const NORMAL: usize = 0;
const BORDER: usize = 1;
const GAME: usize = 2;
const GAME_BORDER: usize = 3;
const RECT: usize = 4;
const RECT_BORDER: usize = 5;

impl Variant {
    unsafe fn cached(&self, sid: usize, rid: *mut u64) -> Id {
        unsafe {
            let state = *(*self.states).add(sid);
            if !state.is_null() && !rid.is_null() {
                *rid = *(*self.ids).add(sid);
            }
            state
        }
    }
    unsafe fn create(&self, sid: usize, descriptor: Id) -> Id {
        unsafe {
            let device = *feo_texture_api.device;
            let state = send!(device,c"newSamplerStateWithDescriptor:",Id=>descriptor;Id);
            if !state.is_null() {
                *(*self.states).add(sid) = state;
                *(*self.ids).add(sid) = send!(state,c"gpuResourceID";u64);
            }
            state
        }
    }
}

fn wrap_mode(w: u8, rect: bool) -> usize {
    match w {
        4 | 5 => 5,
        0 | 7 => 0,
        _ if rect => 0,
        2 | 3 => 1,
        6 => 3,
        _ => 2,
    }
}
fn clamp_lod(low: f32, high: f32) -> (f32, f32) {
    // Maxwell applies the minimum last. Raise Metal's upper clamp to the
    // lower clamp for an inverted range, preserving C comparison/NaN rules.
    let lo = if low > 0.0 { low } else { 0.0 };
    (lo, if high > lo { high } else { lo })
}
#[unsafe(no_mangle)]
unsafe extern "C" fn samp_lod_clamp(low: f32, high: f32, min: *mut f32, max: *mut f32) {
    unsafe {
        (*min, *max) = clamp_lod(low, high);
    }
}
fn anisotropy(value: f32) -> usize {
    value.clamp(1.0, 16.0) as usize
}

#[derive(Debug)]
struct Filters {
    min: usize,
    mag: usize,
    mip: usize,
    reduction: usize,
    low: f32,
    high: f32,
    bias: f32,
}
impl Sampler {
    fn filters(self, rect: bool) -> Filters {
        let min = usize::from(matches!(self.min, 1 | 3 | 5));
        let mag = usize::from(self.mag != 0);
        let mut mip = if rect || self.min <= 1 {
            0
        } else if self.min <= 3 {
            1
        } else {
            2
        };
        let (mut low, mut high) = clamp_lod(self.low, self.high);
        let mut reduction = 0;
        // Metal applies min/max reduction only with linear mip filtering.
        // Keep level 0 pinned on a sampler that originally had no mips.
        if !rect && matches!(self.reduction, 1 | 2) {
            reduction = self.reduction.into();
            if mip == 0 {
                low = 0.0;
                high = 0.0;
            }
            mip = 2;
        }
        Filters {
            min,
            mag,
            mip,
            reduction,
            low,
            high,
            bias: self.bias.clamp(-16.0, 15.99),
        }
    }
    unsafe fn descriptor(self, rect: bool, aniso: usize, primary: i32) -> Owned {
        unsafe {
            let f = self.filters(rect);
            let d = send!(objc_getClass(c"MTLSamplerDescriptor".as_ptr()),c"new";Id);
            if rect {
                send!(d,c"setNormalizedCoordinates:",bool=>false;());
            }
            send!(d,c"setMagFilter:",usize=>f.mag;());
            send!(d,c"setMinFilter:",usize=>f.min;());
            send!(d,c"setMipFilter:",usize=>f.mip;());
            let [s, t, r] = self.wrap.map(|w| wrap_mode(w, rect));
            send!(d,c"setSAddressMode:",usize=>s;());
            send!(d,c"setTAddressMode:",usize=>t;());
            send!(d,c"setRAddressMode:",usize=>r;());
            send!(d,c"setLodMinClamp:",f32=>f.low;());
            send!(d,c"setLodMaxClamp:",f32=>f.high;());
            send!(d,c"setLodBias:",f32=>f.bias;());
            send!(d,c"setMaxAnisotropy:",usize=>aniso;());
            if self.compare != 0 {
                send!(d,c"setCompareFunction:",usize=>usize::from(self.function).wrapping_sub(1);());
            }
            if f.reduction != 0 {
                send!(d,c"setReductionMode:",usize=>f.reduction;());
            }
            send!(d,c"setBorderColor:",usize=>primary as usize;());
            send!(d,c"setSupportArgumentBuffers:",bool=>true;());
            Owned(d)
        }
    }
    unsafe fn effective_aniso(self) -> usize {
        unsafe {
            let floor = feo_texture_api.floor;
            if *floor < 0 {
                *floor = nvn_aniso_env(getenv(c"DM_NVN_ANISO".as_ptr()));
                if *floor != 0 {
                    log!(
                        "DM_NVN_ANISO: surface samplers filter with anisotropy %d or more",
                        *floor
                    );
                }
            }
            anisotropy(nvn_aniso_floor(
                self.min.into(),
                self.mag.into(),
                self.compare.into(),
                self.reduction.into(),
                self.low,
                self.high,
                self.anisotropy,
                *floor,
            ))
        }
    }
    unsafe fn create(self, id: usize, rect: bool) -> Id {
        unsafe {
            let cache = &feo_samplers.variants;
            let mut primary = 0;
            let mut secondary = 0;
            let mut weights = [0f32; 4];
            let twin = nvn_border(
                self.border.as_ptr(),
                self.wrap.as_ptr(),
                self.reduction.into(),
                &mut primary,
                &mut secondary,
                weights.as_mut_ptr(),
            ) != 0;
            let aniso = if rect { 1 } else { self.effective_aniso() };
            let d = self.descriptor(rect, aniso, primary);
            let main = cache[if rect { RECT } else { NORMAL }].create(id, d.0);
            if main.is_null() {
                return NIL;
            }
            let game = anisotropy(self.anisotropy);
            let raised = !rect && aniso != game;
            if raised {
                send!(d.0,c"setMaxAnisotropy:",usize=>game;());
                cache[GAME].create(id, d.0);
                send!(d.0,c"setMaxAnisotropy:",usize=>aniso;());
            }
            if twin {
                send!(d.0,c"setBorderColor:",usize=>secondary as usize;());
                let other = cache[if rect { RECT_BORDER } else { BORDER }].create(id, d.0);
                if !rect {
                    if !other.is_null() {
                        *(*feo_samplers.weights).add(id) = weights;
                        if raised {
                            send!(d.0,c"setMaxAnisotropy:",usize=>game;());
                            cache[GAME_BORDER].create(id, d.0);
                        }
                    }
                    static COUNT: AtomicU32 = AtomicU32::new(0);
                    if COUNT.fetch_add(1, Relaxed) < 16 {
                        let [r, g, b, a] = self.border.map(f64::from);
                        log!(
                            "sampler ID %d: border colour %g,%g,%g,%g, which Metal lacks: Metal colour %d, corrected in the shaders through a twin of colour %d",
                            id as i32,
                            r,
                            g,
                            b,
                            a,
                            primary,
                            secondary
                        );
                    }
                }
            }
            main
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_default_sampler(device: Id, rect: i32, rid: *mut u64) -> Id {
    unsafe {
        let params = Sampler {
            min: 1,
            mag: 1,
            high: 15.0,
            ..Sampler::default()
        };
        let descriptor = params.descriptor(rect != 0, 1, 0);
        let state = send!(device,c"newSamplerStateWithDescriptor:",Id=>descriptor.0;Id);
        *rid = send!(state,c"gpuResourceID";u64);
        state
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn samp_rect(sid: i32, border: i32, rid: *mut u64) -> Id {
    unsafe {
        let api = &feo_texture_api;
        if sid == -1 {
            let state = (api.zero_u)();
            *rid = *api.zero_u_rid;
            return state;
        }
        let s = &feo_samplers;
        let i = sid as usize;
        if sid <= 0 || sid >= *s.count || *(*s.valid).add(i) == 0 {
            return NIL;
        }
        if border != 0 {
            let twin = s.variants[RECT_BORDER].cached(i, rid);
            if !twin.is_null() {
                return twin;
            }
        }
        let cached = s.variants[RECT].cached(i, rid);
        if !cached.is_null() {
            return cached;
        }
        (*(*s.params).add(i)).create(i, true);
        if border != 0 {
            let twin = s.variants[RECT_BORDER].cached(i, rid);
            if !twin.is_null() {
                return twin;
            }
        }
        s.variants[RECT].cached(i, rid)
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn samp_by_id(sid: i32) -> Id {
    unsafe {
        let api = &feo_texture_api;
        if sid == -1 {
            return (api.zero)();
        }
        let limit = (*api.samp_capacity).load(SeqCst);
        if limit != 0 && sid >= limit {
            if increment(api.samp_oob) == 0 {
                log!(
                    "sampler ID %d outside the pool (capacity %d) treated as an empty slot",
                    sid,
                    limit
                );
            }
            return NIL;
        }
        let s = &feo_samplers;
        let i = sid as usize;
        if sid < 0 || sid >= *s.count || *(*s.valid).add(i) == 0 {
            if sid == 0xfff {
                if increment(api.samp_oob) == 0 {
                    log!(
                        "sampler ID %d (all-ones sentinel) not registered: treated as an empty slot",
                        sid
                    );
                }
            } else {
                warn!(12, "sampler ID %d not registered", sid);
            }
            return NIL;
        }
        let cached = s.variants[NORMAL].cached(i, null_mut());
        if !cached.is_null() {
            return cached;
        }
        (*(*s.params).add(i)).create(i, false)
    }
}

unsafe extern "C" {
    fn reg_tex_locked(id: i32, texture: *const Texture, view: *const View) -> i32;
    fn sscanf(source: *const c_char, format: *const c_char, ...) -> i32;
    fn snprintf(dst: *mut c_char, size: usize, format: *const c_char, ...) -> i32;
}

// NVN queue creation captures raster winding separately from later device
// origin changes. The latter still control presentation and viewport setup.
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_set_queue_origin_lower_left(on: i32) {
    unsafe {
        *feo_texture_api.queue_origin = i32::from(on != 0);
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_set_origin_lower_left(on: i32) {
    unsafe {
        if (*feo_texture_api.origin).swap(on, SeqCst) != on {
            let mode = if on != 0 {
                c"lower left (GL)"
            } else {
                c"upper left"
            };
            log!("window origin: %s", mode.as_ptr());
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_set_tex_pool_n(n: i32) {
    unsafe {
        (*feo_texture_api.tex_capacity).store(n, SeqCst);
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_set_samp_pool_n(n: i32) {
    unsafe {
        (*feo_texture_api.samp_capacity).store(n, SeqCst);
    }
}
fn monitor_dimensions() -> Option<(u32, u32)> {
    static SIZE: std::sync::OnceLock<Option<(u32, u32)>> = std::sync::OnceLock::new();
    *SIZE.get_or_init(|| unsafe {
        let value = getenv(c"DM_NVN_TEXINFO".as_ptr());
        let (mut w, mut h) = (0u32, 0u32);
        if !value.is_null() && sscanf(value, c"%ux%u".as_ptr(), &raw mut w, &raw mut h) == 2 {
            Some((w, h))
        } else {
            None
        }
    })
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_reg_tex(tid: i32, t: *const Texture, v: *const View) {
    unsafe {
        let api = &feo_texture_api;
        os_unfair_lock_lock(api.lock);
        let same = reg_tex_locked(tid, t, v);
        os_unfair_lock_unlock(api.lock);
        if same < 0 {
            return;
        }
        if (api.log_want)() == tid {
            let marker = if same != 0 { c"(the same)" } else { c"→" };
            let tex = t.as_ref();
            let view = v.as_ref().copied().unwrap_or_default();
            log!(
                "TREG id %d frame %llu %s ser=%llu %ux%u format=%#x target %d levels %u view %d (levels %d:%u+%u layers %d:%u+%u target %d:%d)",
                tid,
                (*api.frame).load(SeqCst),
                marker.as_ptr(),
                tex.map_or(0, |x| x.serial),
                tex.map_or(0, |x| x.width),
                tex.map_or(0, |x| x.height),
                tex.map_or(0, |x| x.format),
                tex.map_or(-1, |x| x.target),
                tex.map_or(0, |x| x.levels),
                i32::from(!v.is_null()),
                i32::from(view.has(View::LEVELS)),
                u32::from(view.level),
                u32::from(view.levels),
                i32::from(view.has(View::LAYERS)),
                u32::from(view.layer),
                u32::from(view.layers),
                i32::from(view.has(View::TARGET)),
                i32::from(view.target)
            );
        }
        if let (Some((width, height)), Some(tex)) = (monitor_dimensions(), t.as_ref())
            && tex.width == width
            && tex.height == height
        {
            static COUNT: AtomicU64 = AtomicU64::new(0);
            let n = COUNT.fetch_add(1, Relaxed).wrapping_add(1);
            if n <= 40 || n.is_multiple_of(600) {
                let view = v.as_ref().copied().unwrap_or_default();
                let [r, g, b, a] = view.swizzle.map(i32::from);
                let sw = i32::from(tex.swizzle);
                log!(
                    "TEXINFO register id %d ser=%llu format=%#x levels %u creation swizzle %d:%d%d%d%d view %d view swizzle %d:%d%d%d%d view format %d:%#x view levels %d:%u+%u layers %d:%u+%u target %d:%d",
                    tid,
                    tex.serial,
                    tex.format,
                    tex.levels,
                    i32::from(tex.bits & 1),
                    sw & 7,
                    sw >> 3 & 7,
                    sw >> 6 & 7,
                    sw >> 9 & 7,
                    i32::from(!v.is_null()),
                    i32::from(view.has(View::SWIZZLE)),
                    r,
                    g,
                    b,
                    a,
                    i32::from(view.has(View::FORMAT)),
                    u32::from(view.format),
                    i32::from(view.has(View::LEVELS)),
                    u32::from(view.level),
                    u32::from(view.levels),
                    i32::from(view.has(View::LAYERS)),
                    u32::from(view.layer),
                    u32::from(view.layers),
                    i32::from(view.has(View::TARGET)),
                    i32::from(view.target)
                );
            }
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_reg_image(tid: i32, texture: *const Texture, view: *const View) {
    unsafe {
        // Keep explicit image usage on the registration only. The guest's
        // texture may also be used as a compressed render target.
        if texture.is_null() {
            return mtl_reg_tex(tid, texture, view);
        }
        let mut image = texture.read();
        image.flags |= 4;
        mtl_reg_tex(tid, &image, view);
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn pool_type_note(tid: i32, have: i32, want: i32) {
    unsafe {
        let api = &feo_texture_api;
        if tid as usize >= WORDS * 32 || (api.seen)(tid, want) == 0 || *api.pool_log_count >= 256 {
            return;
        }
        let word = api.pool_log.add(tid as usize / 32);
        let bit = 1u32 << (tid & 31);
        if *word & bit != 0 {
            return;
        }
        *word |= bit;
        *api.pool_log_count += 1;
        let tex = (tid < *api.count).then(|| &(*(*api.textures).add(tid as usize)).tex);
        log!(
            "[RED] [pool-type] texture ID %d (ser=%llu %ux%u format %#x target %d) is Metal type %d, read through a type %d texture pool table: left out (dummy), no view serves it",
            tid,
            tex.map_or(0, |x| x.serial),
            tex.map_or(0, |x| x.width),
            tex.map_or(0, |x| x.height),
            tex.map_or(0, |x| x.format),
            tex.map_or(-1, |x| x.target),
            have,
            want
        );
    }
}
static MISMATCHES: AtomicU64 = AtomicU64::new(0);
#[unsafe(no_mangle)]
extern "C" fn mtl_tex_mis_count() -> u64 {
    MISMATCHES.load(Relaxed)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_texture_mismatch(
    mask: *mut u64,
    key: *const c_char,
    stage: i32,
    slot: i32,
    tid: i32,
    t: Id,
    want: usize,
    outcome: *const c_char,
) {
    static SHOWN: AtomicU64 = AtomicU64::new(0);
    MISMATCHES.fetch_add(1, Relaxed);
    if !(0..256).contains(&slot) {
        return;
    }
    unsafe {
        let word = mask.add(slot as usize / 64);
        let bit = 1u64 << (slot & 63);
        if *word & bit != 0 {
            return;
        }
        *word |= bit;
        if SHOWN.fetch_add(1, Relaxed) >= 64 {
            return;
        }
        let api = &feo_texture_api;
        let tex = (tid >= 0 && tid < *api.count)
            .then(|| &*(*api.textures).add(tid as usize))
            .filter(|r| r.ok != 0);
        let have = send!(t,c"textureType";usize);
        let pixel = send!(t,c"pixelFormat";usize);
        let mut info = [0 as c_char; 96];
        if have == BUFFER {
            let offset = send!(t,c"bufferOffset";usize);
            let align = send!(*api.device,c"minimumLinearTextureAlignmentForPixelFormat:",usize=>pixel;usize);
            snprintf(
                info.as_mut_ptr(),
                info.len(),
                c", %lu elements at pool offset %lu, %lu past the linear-texture alignment"
                    .as_ptr(),
                send!(t,c"width";usize),
                offset,
                offset.checked_rem(align).unwrap_or(0),
            );
        }
        log!(
            "[RED] texture type mismatch: shader %s (stage %d) declares slot %d as Metal type %lu, texture ID %d is type %lu (NVN target %d, format %#x, Metal format %lu%s); %s",
            key,
            stage,
            slot,
            want,
            tid,
            have,
            tex.map_or(-1, |r| r.tex.target),
            tex.map_or(0, |r| r.tex.format),
            pixel,
            info.as_ptr(),
            outcome
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_sections_clear_without_disturbing_neighbors() {
        let mut done = vec![u32::MAX; WORDS];
        let mut todo = done.clone();
        let mut typed = vec![u32::MAX; WORDS * 10];
        let mut gpu: Vec<_> = typed.iter().copied().map(AtomicU32::new).collect();
        for i in 0..1024 {
            let word = i * 31;
            let bit = 1u32 << (i % 32);
            let id = (32 * word + i % 32) as i32;
            let clear = i % 2 == 0;
            unsafe {
                feo_texture_forget(
                    id,
                    clear.into(),
                    done.as_mut_ptr(),
                    todo.as_mut_ptr(),
                    typed.as_mut_ptr(),
                    gpu.as_mut_ptr(),
                );
            }
            assert_eq!(done[word], if clear { !bit } else { u32::MAX });
            assert_eq!(todo[word], done[word]);
            for section in 0..10 {
                let index = section * WORDS + word;
                assert_eq!(typed[index], !bit);
                assert_eq!(gpu[index].load(Relaxed), !bit);
                assert_eq!(typed[index + 1], u32::MAX);
            }
        }
        for invalid in [-1, i32::MAX, 1 << 20] {
            unsafe {
                feo_texture_forget(invalid, 1, null_mut(), null_mut(), null_mut(), null_mut());
            }
        }
    }

    #[test]
    fn sparse_mips_never_escape_the_mapped_chain() {
        for shift in 0..16 {
            for length in 1..=16 {
                for first in 0..40 {
                    for levels in [0, 1, 2, 7, 255] {
                        let view = View {
                            flags: View::LEVELS,
                            level: first,
                            levels,
                            ..View::default()
                        };
                        match mip_range(view, shift, length) {
                            Ok(range) => {
                                assert!((first as usize) < shift + length);
                                assert_eq!(range.start, (first as usize).saturating_sub(shift));
                                assert!(range.len >= 1 && range.start + range.len <= length);
                                if levels == 0 {
                                    assert_eq!(range.start + range.len, length);
                                }
                            }
                            Err(index) => assert!(index >= shift + length),
                        }
                    }
                }
            }
        }
    }
    #[test]
    fn layered_reads_preserve_whole_faces() {
        for total in 1..=256 {
            for count in [0, 1, 2, 6, 7, 12, 36, u16::MAX] {
                let view = View {
                    flags: View::LAYERS,
                    layers: count,
                    ..View::default()
                };
                let output = layer_range(view, ARRAY, CUBE, total);
                if let Ok(layers) = output {
                    assert!(layers.slices.len <= total);
                    if layers.kind == CUBE {
                        assert_eq!(layers.slices.len, 6);
                    }
                    if count == 1 && total >= 6 {
                        assert_eq!(layers.kind, CUBE);
                    }
                }
                assert_eq!(bridge(ARRAY, total, CUBES), total - total % 6);
                assert_eq!(bridge(CUBES, total, ARRAY), total * 6);
                assert_eq!(bridge(CUBES, total, D2), 1);
                assert_eq!(bridge(D3, total, ARRAY), 0);
            }
        }
    }
    #[test]
    fn swizzles_respect_in_place_storage_and_depth() {
        let mut pf = 0;
        let bgr = [4, 3, 2, 1];
        assert_eq!(channels(bgr, IDENTITY, true, &mut pf, 40), bgr);
        assert_eq!(channels(bgr, IDENTITY, false, &mut pf, 40), [2, 3, 4, 1]);
        for i in 0..4096u32 {
            let mapping = core::array::from_fn(|channel| ((i >> (channel * 3)) & 7) as u8);
            pf = 55;
            let result = channels(IDENTITY, mapping, false, &mut pf, 252);
            assert_eq!(pf, 252);
            assert!(result.iter().all(|&channel| channel <= 2));
        }
    }
    #[test]
    fn sampler_clamps_and_reduction() {
        for min in 0..=7 {
            for mag in 0..=1 {
                for reduction in 0..=3 {
                    for wrap in 0..=7 {
                        let sampler = Sampler {
                            min,
                            mag,
                            reduction,
                            wrap: [wrap; 3],
                            low: 2.25,
                            high: 0.0,
                            bias: 20.0,
                            ..Sampler::default()
                        };
                        let f = sampler.filters(false);
                        let reduced = matches!(reduction, 1 | 2);
                        assert_eq!(f.min, usize::from(matches!(min, 1 | 3 | 5)));
                        assert_eq!(f.mag, usize::from(mag));
                        assert_eq!(f.reduction, if reduced { reduction.into() } else { 0 });
                        if reduced {
                            assert_eq!(f.mip, 2);
                        }
                        assert_eq!(f.low, if reduced && min < 2 { 0.0 } else { 2.25 });
                        assert_eq!(f.high, f.low);
                        assert_eq!(f.bias, 15.99);
                        let rect = sampler.filters(true);
                        assert_eq!(rect.mip, 0);
                        assert_eq!(rect.reduction, 0);
                        assert!(matches!(wrap_mode(wrap, true), 0 | 5));
                    }
                }
            }
        }
        assert_eq!(clamp_lod(f32::NAN, -2.0), (0.0, 0.0));
        assert_eq!(clamp_lod(3.0, f32::NAN), (3.0, 3.0));
    }
    #[test]
    fn image_integer_views_keep_size_and_class() {
        for bytes in 1..=256 {
            for dpf in [UINT, SINT] {
                let pixel = typed_pixel(bytes, dpf);
                if bytes.is_power_of_two() && bytes <= 16 {
                    assert_eq!(feo_texture_class(pixel), dpf);
                } else {
                    assert_eq!(pixel, 0);
                }
            }
        }
    }
}
