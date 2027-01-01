// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Replay-thread feedback, specialization and diagnostics. Texture and
//! pipeline references in the replay cache belong to the renderer. The
//! shader's compact index arrays are published by the renderer under its
//! existing lock with a release store, after construction here.
use core::ffi::{CStr, c_void};
use core::{
    ffi::c_char,
    mem::{MaybeUninit, offset_of},
    ptr, slice,
};
use std::sync::OnceLock;

type Id = *mut c_void;
#[link(name = "objc")]
unsafe extern "C" {
    fn objc_retain(object: Id) -> Id;
    fn objc_release(object: Id);
    fn objc_msgSend();
    fn sel_registerName(name: Text) -> Id;
}
struct Owned(Id);
impl Drop for Owned {
    fn drop(&mut self) {
        unsafe { objc_release(self.0) }
    }
}
impl Clone for Owned {
    fn clone(&self) -> Self {
        Self(unsafe { objc_retain(self.0) })
    }
}

// A tile check can run hundreds of times a frame. Resolve each selector
// once and use the exact arm64 method signature, including small structs.
macro_rules! send {
    ($obj:expr,$name:literal $(,$ty:ty=>$value:expr)*; $ret:ty) => {{
        static SELECTOR:OnceLock<usize>=OnceLock::new();
        let sel=*SELECTOR.get_or_init(||sel_registerName($name.as_ptr()) as usize) as Id;
        let invoke:unsafe extern "C" fn(Id,Id $(,$ty)*)->$ret =
            core::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        invoke($obj,sel $(,$value)*)
    }};
}
macro_rules! mlog {
    ($format:literal $(,$arg:expr)* $(,)?) => {
        dm_log(concat!("[dm] [nvn-mtl] ",$format,"\0").as_ptr().cast() $(,$arg)*)
    };
}

type Opaque<const N: usize> = [MaybeUninit<u8>; N];
type Text = *const c_char;
unsafe extern "C" {
    fn dm_log(fmt: Text, ...);
    fn free(p: Id);
    fn realloc(old: Id, bytes: usize) -> Id;
}
#[repr(C)]
struct Binding {
    kind: u8,
    rw: u8,
    dtt: u8,
    dpf: u8,
    reg: u16,
    aid: u16,
    off: u16,
    n: u16,
    soff: u16,
    sreg: u8,
    f1d: u8,
    tail: Opaque<12>,
}
#[repr(C)]
struct Buffer {
    stage: i32,
    index: i32,
    address: u64,
    size: u64,
}
#[repr(C)]
struct Texture {
    data: Opaque<120>,
    serial: u64,
}
#[repr(C)]
struct View {
    flags: u8,
    target: u8,
    base: u8,
    levels: u8,
    format: u16,
    layer: u16,
    rest: Opaque<8>,
}
#[repr(C)]
struct Targets {
    n: i32,
    colors: [*const Texture; 8],
    views: [View; 8],
    active: [u8; 8],
    depth: *const Texture,
    depth_view: View,
    has_depth: u8,
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Sampler {
    min: u8,
    mag: u8,
    ws: u8,
    wt: u8,
    wr: u8,
    cmp: u8,
    func: u8,
    reduction: u8,
    low: f32,
    high: f32,
    bias: f32,
    aniso: f32,
    border: [f32; 4],
}
const _: () = {
    assert!(size_of::<Binding>() == 28 && offset_of!(Binding, off) == 8);
    assert!(size_of::<Buffer>() == 24 && size_of::<Texture>() == 128);
    assert!(size_of::<Targets>() == 240 && offset_of!(Targets, depth) == 208);
    assert!(size_of::<Sampler>() == 40);
};
const CBUF: u8 = 1;
const TEX: u8 = 3;
const IMG: u8 = 4;
const TBUF: u8 = 5;
const SBUFP: u8 = 6;
const SAMPT: u8 = 11;
const UBOP: u8 = 12;
const TEXU: u8 = 13;
const SAMPU: u8 = 14;
const SBUFU: u8 = 16;
const TEXD: u8 = 17;
const TEXA: u8 = 19;
const TEXP: u8 = 22;
const TEXH: u8 = 24;
const GMEM: u8 = 28;
const IMGU: u8 = 30;
const TBUFU: u8 = 31;
const SBUFQ: u8 = 33;
const IMGP: u8 = 43;
const IMGQ: u8 = 45;

// Empty shaders may have a null binding array.
unsafe fn items<'a, T>(p: *const T, n: usize) -> &'a [T] {
    if n == 0 {
        &[]
    } else {
        unsafe { slice::from_raw_parts(p, n) }
    }
}

#[repr(C)]
#[derive(Default)]
struct Lists {
    data: *mut u8,
    dsr_mask: u16,
    fb_mask: u16,
    tex: u8,
    buf: u8,
    dsr: u8,
    unknown: u8,
    dsr_bad: u8,
    fb_ok: u8,
}

fn classify(bindings: &[Binding], dynamic: bool, indices: &mut [[u8; 255]; 3]) -> Lists {
    let mut out = Lists {
        dsr_bad: dynamic.into(),
        fb_ok: (!dynamic).into(),
        ..Lists::default()
    };
    for (index, b) in bindings.iter().take(255).enumerate() {
        let texture = matches!(
            b.kind,
            TEX | TBUF | TEXU | TBUFU | IMG | IMGU | IMGQ | TEXD | TEXA | TEXP | TEXH | IMGP
        );
        let unbounded = matches!(b.kind, SBUFP | SBUFU | SBUFQ | GMEM);
        let buffer = unbounded || matches!(b.kind, CBUF | UBOP | TEXU | SAMPU | IMGU | TBUFU);
        if texture {
            indices[0][out.tex as usize] = index as u8;
            out.tex += 1;
        }
        if buffer {
            indices[1][out.buf as usize] = index as u8;
            out.buf += 1;
        }
        if texture || unbounded {
            indices[2][out.dsr as usize] = index as u8;
            out.dsr += 1;
        }
        out.unknown |= u8::from(unbounded);
        if matches!(b.kind, TEXU | TBUFU | IMGU | SBUFU) {
            let mut mask = 1u16.checked_shl(b.reg.into()).unwrap_or(0);
            let mut invalid = mask == 0;
            if b.soff != 0 && b.sreg != 255 {
                let second = 1u16.checked_shl(b.sreg.into()).unwrap_or(0);
                invalid |= second == 0;
                mask |= second;
            }
            out.dsr_mask |= mask;
            out.dsr_bad |= u8::from(invalid);
            if b.kind == TEXU {
                out.fb_mask |= mask;
                out.fb_ok &= u8::from(!invalid);
            }
        } else if matches!(b.kind, SBUFQ | GMEM | IMGQ) {
            out.dsr_bad = 1;
        }
        if matches!(b.kind, TEXA | TEXD | TEXH | TEXP | IMGP | IMGU | IMGQ) {
            out.fb_ok = 0;
        }
    }
    out
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m6fb_lists(
    b: *const Binding,
    n: i32,
    dynamic: i32,
    old: Id,
    out: *mut Lists,
) -> i32 {
    unsafe {
        let mut indices = [[0; 255]; 3];
        let mut result = classify(
            items(b, n.clamp(0, 255) as usize),
            dynamic != 0,
            &mut indices,
        );
        let counts = [result.tex, result.buf, result.dsr];
        let len = counts.iter().map(|&x| x as usize).sum();
        if len == 0 {
            free(old);
        } else {
            result.data = realloc(old, len).cast();
            if result.data.is_null() {
                return 0;
            }
            let mut dst = result.data;
            for (src, count) in indices.iter().zip(counts) {
                ptr::copy_nonoverlapping(src.as_ptr(), dst, count as usize);
                dst = dst.add(count as usize);
            }
        }
        out.write(result);
        1
    }
}

// Unknown-length address reads must be promoted before the next encoder
// opens. Use the same walk for the preflight query and actual promotion.
unsafe extern "C" {
    fn feo_m6fb_ubo_addr(stage: i32, b: *const Binding) -> u64;
    fn feo_m6fb_promote(address: u64, why: Text, query: i32) -> i32;
}
fn handle_address(raw: u64) -> u64 {
    if raw >> 45 == 0 {
        raw
    } else {
        (raw & ((1u64 << 45) - 1)) << 4
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m6fb_large(
    stage: i32,
    query: i32,
    b: *const Binding,
    idx: *const u8,
    n: u8,
    buffers: *const Buffer,
    push: *const u8,
    bytes: usize,
) -> i32 {
    unsafe {
        let mut global = false;
        for &i in items(idx, n.into()) {
            let bind = &*b.add(i as usize);
            let (addr, why) = match bind.kind {
                SBUFP if bind.reg < 16 => {
                    let u = &*buffers.add(bind.reg as usize);
                    if u.address == 0 || u.size != 0 {
                        continue;
                    }
                    (u.address, c"SBUFP size=0")
                }
                SBUFU => (handle_address(feo_m6fb_ubo_addr(stage, bind)), c"SBUFU"),
                SBUFQ => {
                    let off = bind.off as usize;
                    let raw = if off + 8 <= bytes {
                        push.add(off).cast::<u64>().read_unaligned()
                    } else {
                        0
                    };
                    (handle_address(raw), c"SBUFQ")
                }
                GMEM => {
                    if query != 0 && feo_m6fb_promote(0, ptr::null(), query) != 0 {
                        return 1;
                    }
                    global = true;
                    continue;
                }
                _ => continue,
            };
            if feo_m6fb_promote(addr, why.as_ptr(), query) != 0 {
                return 1;
            }
        }
        if global && query == 0 {
            feo_m6fb_promote(0, ptr::null(), query);
        }
        0
    }
}

#[repr(C)]
struct Shape {
    format: usize,
    ty: usize,
    width: usize,
    height: usize,
    layers: usize,
    levels: usize,
}
#[repr(C)]
struct Entry {
    serial: u64,
    bar: u64,
    tex_bar: u64,
    submission: u64,
    last_use: u64,
    draw: u64,
    level: i32,
    layer: i32,
    levels: u32,
    snapshot: Id,
    view: Id,
    format: u32,
    ty: u8,
    swizzle: [u8; 4],
    root: Id,
    source: Id,
    heap: Id,
    sparse_generation: u64,
    incremental: i32,
    full: i32,
    count: i32,
    rects: [[u32; 4]; 16],
}
const _: () = {
    assert!(size_of::<Entry>() == 400 && offset_of!(Entry, snapshot) == 64);
    assert!(offset_of!(Entry, root) == 96 && offset_of!(Entry, rects) == 140);
    assert!(size_of::<Shape>() == 48 && size_of::<Lists>() == 24);
};

#[repr(C)]
struct Cache {
    slots: *mut Entry,
    counter: *mut u64,
    bar: *const u64,
    tex_bar: *const u64,
    submission: *const u64,
    draw: *const u64,
    split_serial: *mut u64,
    split_submission: *const u64,
    split_root: *mut Id,
}
unsafe extern "C" {
    static feo_m6fb_cache: Cache;
    fn feo_m6fb_exhausted();
}

unsafe extern "C" {
    fn own_peek_ref(serial: u64) -> *const c_void;
    fn objc_getProtocol(name: Text) -> Id;
    fn objc_getClass(name: Text) -> Id;
    fn feo_m6fb_replay(target: *const Texture) -> Id;
    fn feo_m6fb_allocate(e: *mut Entry, descriptor: Id) -> i32;
    fn feo_m6fb_texture(tid: i32, serial: u64, locked: i32) -> Id;
}

impl Shape {
    unsafe fn matches(&self, t: Id) -> bool {
        unsafe {
            !t.is_null()
                && send!(t,c"pixelFormat";usize) == self.format
                && send!(t,c"textureType";usize) == self.ty
                && send!(t,c"width";usize) == self.width
                && send!(t,c"height";usize) == self.height
                && send!(t,c"arrayLength";usize) == self.layers
                && send!(t,c"mipmapLevelCount";usize) == self.levels
        }
    }
    unsafe fn descriptor(&self) -> Owned {
        unsafe {
            let class = objc_getClass(c"MTLTextureDescriptor".as_ptr());
            let d = Owned(send!(class,c"new";Id));
            send!(d.0,c"setTextureType:",usize=>self.ty;());
            send!(d.0,c"setPixelFormat:",usize=>self.format;());
            send!(d.0,c"setWidth:",usize=>self.width;());
            send!(d.0,c"setHeight:",usize=>self.height;());
            send!(d.0,c"setArrayLength:",usize=>self.layers;());
            send!(d.0,c"setMipmapLevelCount:",usize=>self.levels;());
            send!(d.0,c"setUsage:",usize=>0x11;());
            send!(d.0,c"setStorageMode:",usize=>2;());
            d
        }
    }
}

unsafe fn serial_root(serial: u64) -> Id {
    if serial == 0 {
        return ptr::null_mut();
    }
    unsafe {
        static TEXTURE: OnceLock<usize> = OnceLock::new();
        let object = Owned(objc_retain(own_peek_ref(serial).cast_mut()));
        if object.0.is_null() {
            return ptr::null_mut();
        }
        let protocol =
            *TEXTURE.get_or_init(|| objc_getProtocol(c"MTLTexture".as_ptr()) as usize) as Id;
        if !send!(object.0,c"conformsToProtocol:",Id=>protocol;bool) {
            return ptr::null_mut();
        }
        root_texture(object.0, 0, 0).0
    }
}

// The original view keeps its entire parent chain alive. Return a borrow,
// not a new ownership claim, just as a parentTexture getter does.
#[unsafe(no_mangle)]
unsafe extern "C" fn fb_mtl_root_off(t: Id, level: *mut usize, layer: *mut usize) -> Id {
    unsafe {
        let (root, lv, sl) = root_texture(t, 0, 0);
        if !level.is_null() {
            *level = lv;
        }
        if !layer.is_null() {
            *layer = sl;
        }
        root
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn fb_rt_root(target: *const Texture, cache: *mut Id) -> Id {
    unsafe {
        if !(*cache).is_null() {
            return *cache;
        }
        if target.is_null() {
            return ptr::null_mut();
        }
        let mut root = serial_root((*target).serial);
        if root.is_null() {
            let base = Owned(feo_m6fb_replay(target));
            root = root_texture(base.0, 0, 0).0;
        }
        *cache = root;
        root
    }
}

unsafe fn aliases(tid: i32, target: *const Texture, cache: *mut Id, locked: i32) -> i32 {
    unsafe {
        let root = fb_rt_root(target, cache);
        if root.is_null() {
            return 0;
        }
        // Serial zero requests the registry's alias candidate, which must
        // still be present. The table scanner already holds its lock.
        let view = Owned(feo_m6fb_texture(tid, 0, locked));
        (!view.0.is_null() && root_texture(view.0, 0, 0).0 == root).into()
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn fb_tid_aliases_rt(tid: i32, target: *const Texture, cache: *mut Id) -> i32 {
    unsafe { aliases(tid, target, cache, 0) }
}

struct Epoch {
    bar: u64,
    tex_bar: u64,
    submission: u64,
    draw: u64,
}
impl Epoch {
    fn live(&self, e: &Entry, image: bool) -> bool {
        e.serial != 0
            && e.tex_bar == self.tex_bar
            && (!image || e.bar == self.bar)
            && e.submission == self.submission
    }
}

fn invalidate(
    cache: &mut [Entry; 8],
    split: &mut u64,
    split_sub: u64,
    split_root: &mut Id,
    submission: u64,
    serial: u64,
    resolve: impl FnOnce() -> Id,
) {
    if serial == 0 {
        return;
    }
    if *split == serial {
        *split = 0;
        *split_root = ptr::null_mut();
    }
    let mut check_alias = *split != 0 && split_sub == submission && !split_root.is_null();
    for e in cache.iter_mut() {
        if e.serial == serial {
            e.bar = u64::MAX;
            e.tex_bar = u64::MAX;
        } else if e.serial != 0
            && e.tex_bar != u64::MAX
            && e.submission == submission
            && !e.root.is_null()
        {
            check_alias = true;
        }
    }
    if !check_alias {
        return;
    }
    let root = resolve();
    if root.is_null() {
        return;
    }
    for e in cache
        .iter_mut()
        .filter(|e| e.submission == submission && e.root == root)
    {
        e.bar = u64::MAX;
        e.tex_bar = u64::MAX;
    }
    if split_sub == submission && *split_root == root {
        *split = 0;
        *split_root = ptr::null_mut();
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m6fb_discard(serial: u64) {
    unsafe {
        let c = &feo_m6fb_cache;
        invalidate(
            &mut *c.slots.cast(),
            &mut *c.split_serial,
            *c.split_submission,
            &mut *c.split_root,
            *c.submission,
            serial,
            || serial_root(serial),
        );
    }
}

struct Key {
    serial: u64,
    root: Id,
    level: i32,
    layer: i32,
}
enum Selection {
    Reuse(usize),
    Copy(usize, bool),
    Held,
    Miss,
}

// One draw can bind multiple snapshots. Its existing bindings must never be
// overwritten. Among the rest prefer stale textures with matching geometry,
// then stale, then matching, using LRU within each rank.
fn select(
    cache: &mut [Entry; 8],
    epoch: &Epoch,
    key: &Key,
    force: bool,
    image: bool,
    lookup: bool,
    shape: impl Fn(&Entry) -> bool,
) -> Selection {
    let mut candidate = None;
    for (i, e) in cache.iter().enumerate() {
        if e.snapshot.is_null()
            || e.level != key.level
            || e.layer != key.layer
            || !(e.serial == key.serial
                || (!key.root.is_null() && e.submission == epoch.submission && e.root == key.root))
        {
            continue;
        }
        if epoch.live(e, image && !lookup) && shape(e) {
            return if lookup || !force || e.draw == epoch.draw {
                Selection::Reuse(i)
            } else {
                Selection::Copy(i, false)
            };
        }
        if candidate.is_none() && e.draw != epoch.draw {
            candidate = Some(i);
        }
    }
    if lookup {
        return Selection::Miss;
    }
    if let Some(i) = candidate {
        let e = &mut cache[i];
        if shape(e) {
            return Selection::Copy(i, false);
        }
        e.serial = 0;
        e.root = ptr::null_mut();
    }
    let mut best = None;
    for (i, e) in cache.iter().enumerate() {
        if e.draw != 0 && e.draw == epoch.draw {
            continue;
        }
        let replace = !shape(e);
        let rank = (epoch.live(e, false), replace, e.last_use, i);
        if best.is_none_or(|previous| rank < previous) {
            best = Some(rank);
        }
    }
    best.map_or(Selection::Held, |(_, replace, _, i)| {
        Selection::Copy(i, replace)
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn fb_snap_shape(
    serial: u64,
    root: Id,
    level: i32,
    layer: i32,
    shape: *const Shape,
    force: i32,
    image: i32,
    fresh: *mut i32,
) -> *mut Entry {
    unsafe {
        let cache = &feo_m6fb_cache;
        let epoch = Epoch {
            bar: *cache.bar,
            tex_bar: *cache.tex_bar,
            submission: *cache.submission,
            draw: *cache.draw,
        };
        let key = Key {
            serial,
            root,
            level,
            layer,
        };
        let choice = select(
            &mut *cache.slots.cast(),
            &epoch,
            &key,
            force != 0,
            image != 0,
            fresh.is_null(),
            |e| (*shape).matches(e.snapshot),
        );
        let slot = match choice {
            Selection::Reuse(i) => {
                if !fresh.is_null() {
                    *fresh = 0;
                }
                cache.slots.add(i)
            }
            Selection::Copy(i, replace) => {
                let p = cache.slots.add(i);
                if replace && feo_m6fb_allocate(p, (*shape).descriptor().0) == 0 {
                    (*p).serial = 0;
                    (*p).root = ptr::null_mut();
                    return ptr::null_mut();
                }
                let e = &mut *p;
                e.serial = serial;
                e.root = root;
                e.level = level;
                e.layer = layer;
                e.bar = *cache.bar;
                e.tex_bar = *cache.tex_bar;
                e.submission = *cache.submission;
                e.levels = 0;
                e.source = ptr::null_mut();
                e.heap = ptr::null_mut();
                e.sparse_generation = 0;
                e.incremental = 0;
                e.full = 0;
                e.count = 0;
                *fresh = 1;
                p
            }
            Selection::Held => {
                feo_m6fb_exhausted();
                return ptr::null_mut();
            }
            Selection::Miss => return ptr::null_mut(),
        };
        *cache.counter = (*cache.counter).wrapping_add(1);
        (*slot).last_use = *cache.counter;
        (*slot).draw = *cache.draw;
        slot
    }
}

#[repr(C)]
#[derive(Default, Clone, Copy, PartialEq, Eq)]
struct Info {
    color: [u32; 8],
    depth: u32,
    stencil: u32,
    samples: u32,
    width: u32,
    height: u32,
}
#[repr(C)]
#[derive(Default)]
struct Prediction {
    key: u64,
    info: Info,
    ok: u8,
    fails: u8,
}
#[repr(C)]
struct Early {
    table: *mut Prediction,
    key: *mut u64,
    early: *mut u64,
    learn: *mut u64,
    hits: *mut u64,
    misses: *mut u64,
    waiting: *mut u64,
}
unsafe extern "C" {
    static feo_m6fb_early: Early;
    fn feo_m6fb_pass(info: *mut Info) -> i32;
}
const _: () = assert!(size_of::<Info>() == 52 && size_of::<Prediction>() == 64);

unsafe fn early_key(vertex: Id, fragment: Id, rt: &Targets) -> u64 {
    let mut hash = 0x9e37_79b9_7f4a_7c15 ^ vertex as u64;
    let mut mix = |v: u64| {
        hash = (hash ^ v).wrapping_mul(0xff51_afd7_ed55_8ccd);
        hash ^= hash >> 29;
    };
    mix(fragment as u64);
    mix(rt.n as u64);
    for i in 0..rt.n.clamp(0, 8) as usize {
        let color = unsafe { rt.colors[i].as_ref() };
        mix(color.map_or(0, |t| t.serial));
        let view = &rt.views[i];
        mix(
            if color.is_some() && rt.active[i] != 0 && view.flags & 1 != 0 {
                u64::from(view.base) + 1
            } else {
                0
            },
        );
    }
    mix(unsafe { rt.depth.as_ref() }.map_or(0, |t| t.serial));
    hash.max(1)
}

impl Prediction {
    fn learn(&mut self, key: u64, now: Info, merged: bool) {
        if self.key != key {
            self.key = key;
            self.fails = 0;
        }
        self.info = now;
        self.ok = (!merged).into();
    }
    fn verify(&mut self, key: u64, now: Info, merged: bool) -> bool {
        if self.key != key {
            return false;
        }
        if !merged && self.info == now {
            return true;
        }
        self.info = now;
        self.fails = self.fails.saturating_add(1);
        false
    }
}

// A draw that opens its own pass only plans against previously observed
// formats. A mismatch must reopen with a snapshot, even on the first miss.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m6fb_after(draw: u64, pass: u64) -> i32 {
    unsafe {
        let state = &feo_m6fb_early;
        let key = *state.key;
        let row = &mut *state.table.add((key & 63) as usize);
        let mut now = Info::default();
        if *state.learn == draw {
            *state.learn = 0;
            let merged = feo_m6fb_pass(&mut now) != 0;
            row.learn(key, now, merged);
            return 1;
        }
        if *state.early != draw {
            return 1;
        }
        *state.early = 0;
        let merged = feo_m6fb_pass(&mut now) != 0;
        if row.verify(key, now, merged) {
            *state.hits = (*state.hits).wrapping_add(1);
            return 1;
        }
        *state.misses = (*state.misses).wrapping_add(1);
        static FIRST: std::sync::Once = std::sync::Once::new();
        FIRST.call_once(||dm_log(c"[dm] [nvn-mtl] same-pass feedback sampling: a draw planned a tile read for the pass it opens, and another pass opened (formats, size or a slice-merged pass); it takes a snapshot (first case pass %llu)".as_ptr(),pass));
        0
    }
}

#[repr(C)]
struct Fetches {
    reg: [u8; 32],
    location: [u8; 32],
    output: [u8; 8],
    mixed: [u64; 4],
    attributes: Opaque<64>,
    affine: Opaque<512>,
    scale: [[u32; 2]; 32],
}
#[repr(C)]
struct Plan {
    program: Id,
    vertex: Id,
    fragment: Id,
    targets: *const Targets,
    bindings: *const Binding,
    fetches: *const Fetches,
    uniforms: *const Buffer,
    indices: *const u8,
    written: u32,
    projective: u32,
    position: u32,
    active: i32,
    tiled: i32,
    textures: u8,
    count: u8,
    color_mask: u8,
}
const _: () = {
    assert!(size_of::<Plan>() == 88);
    assert!(offset_of!(Fetches, scale) == 680 && size_of::<Fetches>() == 936);
};
unsafe extern "C" {
    fn feo_m6fb_policy(fs: Id, info: *const Info, learn: i32) -> i32;
    fn feo_m6fb_can_learn() -> i32;
    fn feo_m6fb_screen(pr: Id, location: i32, width: usize, height: usize) -> i32;
    fn feo_m6fb_pending(address: u64, out: *mut f32) -> i32;
    fn feo_m6fb_bound(reg: i32, serial: *mut u64, location: *mut u64) -> i32;
    fn feo_m6fb_tag(target: *const Texture) -> u64;
    fn feo_m6fb_integer(format: usize) -> i32;
    fn feo_m6fb_channels(format: usize) -> u32;
    fn feo_m6fb_specialize(
        plan: *const Plan,
        info: *const Info,
        fx: *const i32,
        mask: u8,
        map: *const u8,
    ) -> i32;
    fn mtl_addr(address: u64, size: u64, buf: *mut Id, offset: *mut u64) -> i32;
}

unsafe fn contents(address: u64, n: u64) -> Option<*const u8> {
    unsafe {
        let mut buffer = ptr::null_mut();
        let mut offset = 0;
        if mtl_addr(address, n, &mut buffer, &mut offset) == 0 {
            return None;
        }
        let data = send!(buffer,c"contents";*const u8);
        if data.is_null() {
            None
        } else {
            Some(data.add(offset as usize))
        }
    }
}

// A queued write takes precedence over mapped memory. Never fall back to
// memory on an overlapping write that cannot be read from the queue.
unsafe fn uniform(uniforms: *const Buffer, reference: u32) -> Option<f32> {
    let slot = (reference >> 16) as usize;
    if slot >= 16 {
        return None;
    }
    let offset = u64::from(reference & 0x3fff) * 4;
    unsafe {
        let binding = &*uniforms.add(slot);
        if binding.address == 0 || offset + 4 > binding.size {
            return None;
        }
        let address = binding.address.wrapping_add(offset);
        let mut value = 0.;
        match feo_m6fb_pending(address, &mut value) {
            1 => Some(value),
            0 => Some(contents(address, 4)?.cast::<f32>().read_unaligned()),
            _ => None,
        }
    }
}
fn at_center(scale: f32, extent: u32) -> bool {
    let size = f64::from(extent);
    extent != 0 && (f64::from(scale) * size - 1.).abs() * size < 1. / 256.
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Swizzle([u8; 4]);
#[unsafe(no_mangle)]
extern "C" fn feo_m6fb_swizzle(channels: Swizzle, present: u32) -> i32 {
    channels
        .0
        .into_iter()
        .enumerate()
        .all(|(i, c)| c == 2 + i as u8 || (present >> i & 1 == 0 && c == u8::from(i == 3)))
        .into()
}

unsafe fn root_texture(mut t: Id, mut level: usize, mut layer: usize) -> (Id, usize, usize) {
    unsafe {
        loop {
            let parent = send!(t,c"parentTexture";Id);
            if parent.is_null() {
                return (t, level, layer);
            }
            level = level.wrapping_add(send!(t,c"parentRelativeLevel";usize));
            layer = layer.wrapping_add(send!(t,c"parentRelativeSlice";usize));
            t = parent;
        }
    }
}

unsafe fn view_matches(t: Id, b: &Binding, rt: &Targets, index: usize, info: &Info) -> bool {
    unsafe {
        if b.dtt != 2
            || send!(t,c"textureType";usize) != 2
            || send!(t,c"mipmapLevelCount";usize) != 1
            || send!(t,c"sampleCount";usize) != 1
        {
            return false;
        }
        let format = send!(t,c"pixelFormat";usize);
        // Metal requires a floating-point attachment for a tile read as float.
        if format != info.color[index] as usize
            || feo_m6fb_integer(format) != 0
            || feo_m6fb_swizzle(send!(t,c"swizzle";Swizzle), feo_m6fb_channels(format)) == 0
        {
            return false;
        }
        let view = &rt.views[index];
        let flags = if rt.active[index] != 0 { view.flags } else { 0 };
        let level = if flags & 1 != 0 { view.base } else { 0 };
        let layer = if flags & 2 != 0 { view.layer } else { 0 };
        let (base, tl, ts) = root_texture(t, 0, 0);
        if tl != level as usize || ts != layer as usize {
            return false;
        }
        let width = send!(base,c"width";usize).wrapping_shr(tl as u32).max(1);
        let height = send!(base,c"height";usize).wrapping_shr(tl as u32).max(1);
        width == info.width as usize && height == info.height as usize
    }
}

impl Plan {
    // Every fetch of the slot must be this pixel. A tiled barrier supplies
    // this guarantee even when the shader's varying could not be proven.
    unsafe fn redirect(&self, reg: u16, index: i32, info: &Info, fx: &mut [i32; 32]) -> bool {
        unsafe {
            let fetch = &*self.fetches;
            if fetch.mixed[reg as usize >> 6] >> (reg & 63) & 1 != 0 {
                return false;
            }
            let mut matches = 0u32;
            for c in 0..self.count.min(32) as usize {
                if u16::from(fetch.reg[c]) != reg {
                    continue;
                }
                let proven = if self.position >> c & 1 != 0 {
                    let [x, y] = fetch.scale[c];
                    let (w, h) = (info.width, info.height);
                    w != 0
                        && h != 0
                        && uniform(self.uniforms, x).is_some_and(|u| at_center(u, w))
                        && uniform(self.uniforms, y).is_some_and(|v| at_center(v, h))
                } else {
                    self.projective >> c & 1 != 0
                        && feo_m6fb_screen(
                            self.program,
                            i32::from(fetch.location[c]),
                            info.width as usize,
                            info.height as usize,
                        ) != 0
                };
                if !proven && self.tiled == 0 {
                    return false;
                }
                matches |= 1 << c;
            }
            if matches == 0 {
                return false;
            }
            while matches != 0 {
                fx[matches.trailing_zeros() as usize] = index;
                matches &= matches - 1;
            }
            true
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m6fb_plan(p: &Plan, tile: &mut [u64; 4]) -> i32 {
    unsafe {
        let state = &feo_m6fb_early;
        let rt = &*p.targets;
        let mut info = Info::default();
        let mut learn = false;
        if p.active != 0 {
            if feo_m6fb_pass(&mut info) != 0 {
                return 0;
            }
        } else {
            if feo_m6fb_can_learn() == 0 {
                return 0;
            }
            let key = early_key(p.vertex, p.fragment, rt);
            *state.key = key;
            let e = &*state.table.add((key & 63) as usize);
            if e.key != key {
                learn = true;
            } else if e.ok == 0 || e.fails >= 3 {
                return 0;
            } else {
                info = e.info;
            }
        }
        if feo_m6fb_policy(p.fragment, &info, learn.into()) == 0 {
            return 0;
        }
        let count = rt.n.clamp(0, 8) as usize;
        let mut locations = [0; 8];
        let mut roots = [ptr::null_mut(); 8];
        let mut targets = p.written & ((1 << count) - 1);
        for (i, loc) in locations.iter_mut().enumerate().take(count) {
            if rt.colors[i].is_null() {
                targets &= !(1 << i);
            }
            if targets >> i & 1 != 0 {
                *loc = feo_m6fb_tag(rt.colors[i]);
            }
        }
        if targets == 0 {
            return 0;
        }
        let mut fx = [-1; 32];
        let mut mask = 0;
        for &i in items(p.indices, p.textures.into()) {
            let b = &*p.bindings.add(i as usize);
            if b.kind != TEX || b.reg >= 256 {
                continue;
            }
            let (mut serial, mut loc) = (0, 0);
            let tid = feo_m6fb_bound(b.reg.into(), &mut serial, &mut loc);
            if tid < 0 || serial == 0 {
                continue;
            }
            let mut remaining = targets;
            let mut attachments = 0u32;
            while remaining != 0 {
                let k = remaining.trailing_zeros() as usize;
                remaining &= remaining - 1;
                let color = rt.colors[k];
                if (*color).serial == serial
                    || (loc != 0
                        && loc == locations[k]
                        && aliases(tid, color, &mut roots[k], 0) != 0)
                {
                    attachments |= 1 << k;
                }
            }
            if attachments == 0 {
                continue;
            }
            // The registry lock protects both the serial check and retain.
            let view = Owned(feo_m6fb_texture(tid, serial, 0));
            if view.0.is_null() {
                continue;
            }
            if learn {
                *state.learn = *feo_m6fb_cache.draw;
                return 0;
            }
            // The renderer chooses the first matching color slot, even if
            // a later alias would also be a candidate.
            let k = attachments.trailing_zeros() as usize;
            if view_matches(view.0, b, rt, k, &info) && p.redirect(b.reg, k as i32, &info, &mut fx)
            {
                mask |= 1 << k;
                tile[b.reg as usize >> 6] |= 1u64 << (b.reg & 63);
            }
        }
        if mask == 0 {
            return 0;
        }
        let map: [u8; 8] = core::array::from_fn(|i| {
            if p.color_mask >> i & 1 != 0 {
                i as u8
            } else {
                255
            }
        });
        let built = feo_m6fb_specialize(p, &info, fx.as_ptr(), mask, map.as_ptr());
        if built <= 0 {
            if built == 0 {
                *state.waiting = (*state.waiting).wrapping_add(1);
            }
            *tile = [0; 4];
            return 0;
        }
        if p.active == 0 {
            *state.early = *feo_m6fb_cache.draw;
        }
        1
    }
}

// Include the next level fetched with zero weight by linear mip filtering.
fn reach(sampler: &Sampler, n: i32) -> Option<[i32; 3]> {
    if n <= 0 {
        return None;
    }
    if sampler.min < 2 {
        return Some([0; 3]);
    }
    if sampler.low.is_nan() || sampler.high.is_nan() {
        return None;
    }
    let a = sampler.low.clamp(0., 16.);
    let b = sampler.high.max(a).min(16.);
    let s = b.ceil() as i32;
    let h = if sampler.min >= 4 {
        (b.floor() as i32 + 1).max(s)
    } else {
        s
    };
    Some([a.floor() as i32, s, h].map(|x| x.min(n - 1)))
}
unsafe extern "C" {
    fn feo_m6fb_sampler(sid: i32, sampler: *mut Sampler) -> i32;
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m6fb_reach(
    bindings: *const Binding,
    count: i32,
    reg: u32,
    sid: i32,
    n: i32,
    lo: *mut i32,
    hs: *mut i32,
    hi: *mut i32,
) -> i32 {
    unsafe {
        if sid <= 0
            || n < 1
            || !items(bindings, count.max(0) as usize)
                .iter()
                .any(|b| b.kind == SAMPT && u32::from(b.reg) == reg)
        {
            return 0;
        }
        let mut sp = Sampler::default();
        if feo_m6fb_sampler(sid, &mut sp) == 0 {
            return 0;
        }
        let Some([a, s, h]) = reach(&sp, n) else {
            return 0;
        };
        *lo = a;
        *hs = s;
        *hi = h;
        1
    }
}

const DEPTH16: u32 = 250;
const DEPTH32: u32 = 252;
const STENCIL: u32 = 253;
const DEPTH_STENCIL: u32 = 260;
const X32_STENCIL: u32 = 261;
#[unsafe(no_mangle)]
extern "C" fn feo_m6fb_planes(format: u32, dummy: i32) -> u32 {
    if dummy != 0 {
        return 0;
    }
    match format {
        DEPTH16 | DEPTH32 | DEPTH_STENCIL => 1,
        STENCIL | X32_STENCIL => 2,
        _ => 3,
    }
}
#[repr(C)]
struct Handles {
    local: Id,
    bindings: *const Binding,
    indices: *const u8,
    target: *const Texture,
    location: u64,
    root: *mut Id,
    count: i32,
    arrays: i32,
}
#[repr(C)]
struct Table {
    serials: *const u64,
    words: *const u32,
    count: u32,
}
unsafe extern "C" {
    fn feo_m6fb_table_lock(b: *const Binding, out: *mut Table);
    fn feo_m6fb_table_unlock();
    fn feo_m6fb_table_id(handle: u32, location: u64) -> i32;
    fn feo_m6fb_local(
        local: Id,
        b: *const Binding,
        k: i32,
        serial: *mut u64,
        location: *mut u64,
    ) -> i32;
    fn fb_depth_planes_ex(tid: i32, serial: u64, b: *const Binding) -> u32;
}
unsafe fn table_hit(h: &Handles, b: &Binding, serial: u64) -> bool {
    unsafe {
        let mut table = MaybeUninit::<Table>::uninit();
        feo_m6fb_table_lock(b, table.as_mut_ptr());
        let table = table.assume_init();
        let hit = items(table.serials, table.count as usize)
            .iter()
            .enumerate()
            .any(|(i, &s)| {
                if s == 0 {
                    return false;
                }
                if s == serial {
                    return true;
                }
                if h.location == 0 || table.words.is_null() {
                    return false;
                }
                let tid = feo_m6fb_table_id(*table.words.add(2 * i), h.location);
                tid >= 0 && aliases(tid, h.target, h.root, 1) != 0
            });
        feo_m6fb_table_unlock();
        hit
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m6fb_read_planes(h: &Handles) -> u32 {
    unsafe {
        let serial = (*h.target).serial;
        let mut planes = 0;
        for &index in items(h.indices, h.count.max(0) as usize) {
            let b = &*h.bindings.add(index as usize);
            match b.kind {
                TEXA if h.arrays != 0 => return 3,
                TEXH if table_hit(h, b, serial) => return 3,
                TEXU => {
                    for k in 0..b.n.max(1) {
                        let (mut s, mut loc) = (0, 0);
                        let tid = feo_m6fb_local(h.local, b, k.into(), &mut s, &mut loc);
                        if tid < 0 || s == 0 {
                            continue;
                        }
                        if s == serial
                            || (loc != 0
                                && h.location == loc
                                && aliases(tid, h.target, h.root, 0) != 0)
                        {
                            planes |= fb_depth_planes_ex(tid, s, ptr::null());
                            if planes == 3 {
                                return 3;
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        planes
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn fb_live(e: &Entry, image: i32) -> i32 {
    unsafe {
        let c = &feo_m6fb_cache;
        Epoch {
            bar: *c.bar,
            tex_bar: *c.tex_bar,
            submission: *c.submission,
            draw: *c.draw,
        }
        .live(e, image != 0)
        .into()
    }
}

#[unsafe(no_mangle)]
extern "C" fn feo_m6fb_projective(
    mask: u32,
    location: i32,
    swizzle: &[u8; 4],
    viewport: &[f32; 4],
    active: i32,
    w: usize,
    h: usize,
) -> i32 {
    ((0..32).contains(&location)
        && mask >> location & 1 != 0
        && *swizzle == [0; 4]
        && (active == 0 || *viewport == [0., 0., w as f32, h as f32]))
    .into()
}

// DM_NVN_KEYDUMP and DM_NVN_KEYSNAP. These run on the serialized replay
// thread. A pass holds its own references to attachments until rp_end;
// armed draws take another set before the pass is closed for readback.
#[repr(C)]
struct SamplerEntry {
    reg: i32,
    sid: i32,
    sampler: Sampler,
}
#[repr(C)]
struct Stream {
    stride: u32,
    divisor: u32,
}
#[repr(C)]
struct Range {
    address: u64,
    size: u64,
}
#[repr(C)]
struct Diagnostic {
    left: *mut i32,
    watch: *mut i32,
    armed: *mut i32,
    pass_count: *mut i32,
    seq: *mut i32,
    dump_left: *mut i32,
    frame: *mut u64,
    pass: *mut u64,
    samplers: *mut SamplerEntry,
    targets: *const Targets,
    attr: *const u32,
    nattr: *const i32,
    streams: *const Stream,
    nstreams: *const i32,
    buffers: *const Range,
    uniforms: *const [Buffer; 16],
    viewport: *const [f32; 4],
    has_vp: *const i32,
    scissor: *const [usize; 4],
}
#[repr(C)]
struct Draw {
    keys: [Text; 2],
    bindings: [*const Binding; 2],
    counts: [i32; 2],
    primitive: i32,
    vertices: i32,
    instances: i32,
    first: i32,
    base_vertex: i32,
    base_instance: i32,
    indexed: i32,
    frame: u64,
    pass: u64,
}
const _: () = assert!(size_of::<Draw>() == 88 && size_of::<Diagnostic>() == 152);

unsafe extern "C" {
    static feo_m6fb_diagnostics: Diagnostic;
    static __stderrp: Id;
    fn fprintf(f: Id, fmt: Text, ...) -> i32;
    fn snprintf(dst: *mut c_char, cap: usize, fmt: Text, ...) -> i32;
    fn getenv(key: Text) -> *mut c_char;
    fn atoi(s: Text) -> i32;
    fn strtoul(s: Text, end: *mut *mut c_char, base: i32) -> u64;
    fn mkdir(path: Text, mode: u16) -> i32;
    fn fopen(path: Text, mode: Text) -> Id;
    fn fclose(f: Id) -> i32;
    fn fwrite(bytes: *const c_void, size: usize, n: usize, f: Id) -> usize;
    fn feo_m6fb_hits(addr: u64, size: u64) -> i32;
    fn feo_m6fb_frame() -> u64;
    fn feo_m6fb_end();
    fn feo_m6fb_block(format: usize) -> i32;
    fn mtl_pf_bytes(format: usize) -> usize;
    fn feo_m6fb_encode(
        root: Id,
        layer: usize,
        level: usize,
        z: usize,
        w: usize,
        h: usize,
        row: usize,
        size: usize,
        opt: usize,
    ) -> Id;
    fn feo_m6fb_wait(n: i32) -> i32;
    fn feo_m6fb_return(buffer: Id, done: i32);
}

struct Dump {
    key: [u8; 24],
    count: usize,
    every: i32,
    last: u64,
}
static mut DUMP: Dump = Dump {
    key: [0; 24],
    count: 0,
    every: 0,
    last: u64::MAX,
};
impl Dump {
    unsafe fn wanted(&mut self, left: &mut i32, fs: Text) -> bool {
        unsafe {
            if *left < 0 {
                *left = 0;
                let value = getenv(c"DM_NVN_KEYDUMP".as_ptr());
                if !value.is_null() && *value != 0 {
                    let mut parts = CStr::from_ptr(value).to_bytes().split(|&c| c == b':');
                    let prefix = parts.next().unwrap_or_default();
                    self.count = prefix.len().min(23);
                    self.key[..self.count].copy_from_slice(&prefix[..self.count]);
                    self.key[self.count] = 0;
                    *left = parts.next().map_or(6, |s| atoi(s.as_ptr().cast()));
                    self.every = parts.next().map_or(0, |s| atoi(s.as_ptr().cast()));
                    let interval = if self.every != 0 {
                        c", at most once every that many frames"
                    } else {
                        c""
                    };
                    mlog!(
                        "DM_NVN_KEYDUMP: fragment shader %s, %d draws logged in detail%s ([kd] / [pass] lines)",
                        self.key.as_ptr(),
                        *left,
                        interval.as_ptr()
                    );
                }
            }
            if *left <= 0
                || fs.is_null()
                || !CStr::from_ptr(fs)
                    .to_bytes()
                    .starts_with(&self.key[..self.count])
            {
                return false;
            }
            let frame = feo_m6fb_frame();
            if self.every > 0
                && self.last != u64::MAX
                && frame < self.last.wrapping_add(self.every as u64)
            {
                return false;
            }
            self.last = frame;
            *left -= 1;
            true
        }
    }
}

unsafe fn floats(label: &CStr, reg: i32, address: u64, size: u64, cap: u64) {
    unsafe {
        let name = label.as_ptr();
        if address == 0 || size == 0 {
            fprintf(__stderrp, c"[kd]   %s r%d unbound\n".as_ptr(), name, reg);
            return;
        }
        let n = (size.min(cap) / 4) as usize;
        let Some(data) = contents(address, (n * 4).max(1) as u64) else {
            fprintf(
                __stderrp,
                c"[kd]   %s r%d addr=%#llx not in a memory pool\n".as_ptr(),
                name,
                reg,
                address,
            );
            return;
        };
        let pending = if feo_m6fb_hits(address, size) != 0 {
            c" (pending writes in this submission)"
        } else {
            c""
        };
        fprintf(
            __stderrp,
            c"[kd]   %s r%d addr=%#llx size=%llu%s\n".as_ptr(),
            name,
            reg,
            address,
            size,
            pending.as_ptr(),
        );
        for i in (0..n).step_by(16) {
            let mut line = [0; 1024];
            let mut end = 0;
            for k in i..n.min(i + 16) {
                let value = data.cast::<f32>().add(k).read_unaligned();
                let len = snprintf(
                    line.as_mut_ptr().add(end),
                    line.len() - end,
                    c" %.6g".as_ptr(),
                    f64::from(value),
                );
                if len < 0 || end + len as usize >= line.len() - 24 {
                    break;
                }
                end += len as usize;
            }
            fprintf(
                __stderrp,
                c"[kd]     +%#06llx%s\n".as_ptr(),
                i * 4,
                line.as_ptr(),
            );
        }
    }
}
impl Draw {
    unsafe fn streams(&self, detail: bool) {
        unsafe {
            let state = &feo_m6fb_diagnostics;
            for i in 0..(*state.nstreams).clamp(0, 16) as usize {
                let stream = &*state.streams.add(i);
                let buffer = &*state.buffers.add(i);
                if detail {
                    fprintf(
                        __stderrp,
                        c"[kd]   stream %d stride %u divisor %u buffer %#llx size %llu\n".as_ptr(),
                        i as i32,
                        stream.stride,
                        stream.divisor,
                        buffer.address,
                        buffer.size,
                    );
                }
                if stream.stride == 0 || buffer.address == 0 {
                    continue;
                }
                let (first, count) = if stream.divisor != 0 {
                    (self.base_instance, self.instances.min(8))
                } else {
                    (
                        if self.indexed != 0 {
                            self.base_vertex
                        } else {
                            self.first
                        },
                        4,
                    )
                };
                let offset = (first as u64).wrapping_mul(stream.stride.into());
                let bytes = (count as u64).wrapping_mul(stream.stride.into());
                if offset < buffer.size {
                    floats(
                        c"stream",
                        i as i32,
                        buffer.address.wrapping_add(offset),
                        bytes.min(buffer.size - offset),
                        512,
                    );
                }
            }
        }
    }
    unsafe fn dump(&self) {
        unsafe {
            let state = &feo_m6fb_diagnostics;
            let rt = &*state.targets;
            let target = if rt.n != 0 && !rt.colors[0].is_null() {
                c"yes"
            } else {
                c"no"
            };
            fprintf(__stderrp,c"[kd] F%llu pass %llu vs=%s fs=%s prim %d vertices %d instances %d first %d base_vertex %d base_instance %d target %s\n".as_ptr(),
                self.frame,self.pass,self.keys[0],self.keys[1],self.primitive,self.vertices,self.instances,self.first,self.base_vertex,self.base_instance,target.as_ptr());
            for i in 0..(*state.nattr).clamp(0, 32) as usize {
                let attr = *state.attr.add(i);
                fprintf(
                    __stderrp,
                    c"[kd]   attr %d format %#x offset %u stream %u\n".as_ptr(),
                    i as i32,
                    attr & 255,
                    (attr >> 8) & 0x7ffff,
                    attr >> 27,
                );
            }
            self.streams(true);
            for (i, name) in [c"vertex uniform", c"fragment uniform"]
                .into_iter()
                .enumerate()
            {
                for b in items(self.bindings[i], self.counts[i].max(0) as usize) {
                    if b.kind == CBUF && b.reg < 16 {
                        let u = &(*state.uniforms.add(i))[b.reg as usize];
                        floats(name, i32::from(b.reg), u.address, u.size, 4096);
                    }
                }
            }
        }
    }
}

#[derive(Clone)]
struct Image {
    texture: Owned,
    slot: i32,
    image: bool,
    serial: u64,
    level: usize,
    layer: usize,
    format: usize,
    swizzle: Swizzle,
}
impl Image {
    unsafe fn new(
        texture: Id,
        slot: i32,
        image: bool,
        serial: u64,
        level: usize,
        layer: usize,
    ) -> Self {
        unsafe {
            Self {
                texture: Owned(objc_retain(texture)),
                slot,
                image,
                serial,
                level,
                layer,
                format: send!(texture,c"pixelFormat";usize),
                swizzle: send!(texture,c"swizzle";Swizzle),
            }
        }
    }
}

struct Capture {
    key: [u8; 24],
    prefix: usize,
    format: u32,
    directory: [u8; 512],
    next: i32,
    sources: Vec<Image>,
    pass: Vec<Image>,
    attachments: Vec<Image>,
    samplers: usize,
}
static mut CAPTURE: Capture = Capture::new();

impl Capture {
    const fn new() -> Self {
        Self {
            key: [0; 24],
            prefix: 0,
            format: 0,
            directory: [0; 512],
            next: 0,
            sources: Vec::new(),
            pass: Vec::new(),
            attachments: Vec::new(),
            samplers: 0,
        }
    }
    // The final colon separates the path. Earlier optional fields retain
    // the C parser's base-0 format and decimal count conventions.
    fn parse(&mut self, spec: &[u8]) -> Result<i32, &'static CStr> {
        let Some(last) = spec
            .iter()
            .rposition(|&c| c == b':')
            .filter(|&i| i > 0 && i + 1 < spec.len())
        else {
            return Err(c"expected <fs key>[:<fmt>[:<count>]]:<dir>");
        };
        let settings = &spec[..last];
        let dir = &spec[last + 1..];
        let dir = &dir[..dir.len().min(511)];
        self.directory[..dir.len()].copy_from_slice(dir);
        self.directory[dir.len()] = 0;
        let mut bytes = [0u8; 128];
        let n = settings.len().min(127);
        bytes[..n].copy_from_slice(&settings[..n]);
        let mut fields = bytes[..n].split(|&c| c == b':');
        let prefix = fields.next().unwrap_or_default();
        if prefix.is_empty() {
            return Err(c"empty shader key prefix");
        }
        self.prefix = prefix.len().min(23);
        self.key[..self.prefix].copy_from_slice(&prefix[..self.prefix]);
        self.key[self.prefix] = 0;
        self.format = fields
            .next()
            .filter(|s| !s.is_empty())
            .map_or(0, |x| unsafe {
                strtoul(x.as_ptr().cast(), ptr::null_mut(), 0) as u32
            });
        Ok(fields
            .next()
            .filter(|s| !s.is_empty())
            .map_or(1, |x| unsafe { atoi(x.as_ptr().cast()) }.max(1)))
    }
    unsafe fn init(&mut self) -> bool {
        unsafe {
            let left = feo_m6fb_diagnostics.left;
            if *left < 0 {
                *left = 0;
                let value = getenv(c"DM_NVN_KEYSNAP".as_ptr());
                if !value.is_null() && *value != 0 {
                    match self.parse(CStr::from_ptr(value).to_bytes()) {
                        Err(message) => {
                            mlog!("[RED] DM_NVN_KEYSNAP=%s: %s", value, message.as_ptr());
                        }
                        Ok(count) => {
                            *left = count;
                            let any = if self.format == 0 { c" (any)" } else { c"" };
                            mlog!(
                                "DM_NVN_KEYSNAP: fragment shader %s, format %u%s, up to %d draw(s) → %s ([keysnap] lines)",
                                self.key.as_ptr(),
                                self.format,
                                any.as_ptr(),
                                count,
                                self.directory.as_ptr()
                            );
                        }
                    }
                }
            }
            *left > 0
        }
    }
    unsafe fn clear_draw(&mut self) {
        self.sources.clear();
        self.attachments.clear();
        self.samplers = 0;
        unsafe {
            *feo_m6fb_diagnostics.watch = 0;
            *feo_m6fb_diagnostics.armed = 0;
        }
    }
    unsafe fn record(&mut self, draw: &Draw) -> i32 {
        unsafe {
            if self.format != 0
                && !self
                    .sources
                    .iter()
                    .chain(&self.pass)
                    .any(|x| x.format as u32 == self.format)
            {
                self.clear_draw();
                return 0;
            }
            self.attachments.clone_from(&self.pass);
            let state = &feo_m6fb_diagnostics;
            *state.seq = self.next;
            self.next = self.next.wrapping_add(1);
            *state.frame = draw.frame;
            *state.pass = draw.pass;
            let [x, y, w, h] = *state.scissor;
            let [vx, vy, vw, vh] = if *state.has_vp != 0 {
                *state.viewport
            } else {
                [0.; 4]
            };
            mlog!(
                "[keysnap] #%d F%llu pass %llu vs=%s fs=%s prim=%d vc=%d inst=%d sc=%lu,%lu,%lu,%lu vp=%g,%g,%g,%g src=%d att=%d",
                *state.seq,
                draw.frame,
                draw.pass,
                draw.keys[0],
                draw.keys[1],
                draw.primitive,
                draw.vertices,
                draw.instances,
                x,
                y,
                w,
                h,
                f64::from(vx),
                f64::from(vy),
                f64::from(vw),
                f64::from(vh),
                self.sources.len() as i32,
                self.attachments.len() as i32
            );
            for entry in items(state.samplers, self.samplers) {
                let s = &entry.sampler;
                mlog!(
                    "[keysnap]   samp reg%d sid=%d mag=%d min=%d wrap=%d,%d,%d lod=%g..%g aniso=%g cmp=%d/%d",
                    entry.reg,
                    entry.sid,
                    s.mag as i32,
                    s.min as i32,
                    s.ws as i32,
                    s.wt as i32,
                    s.wr as i32,
                    f64::from(s.low),
                    f64::from(s.high),
                    f64::from(s.aniso),
                    s.cmp as i32,
                    s.func as i32
                );
            }
            draw.streams(false);
            *state.left -= 1;
            *state.armed = 1;
            1
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m6fb_wanted(fs: Text) -> i32 {
    unsafe {
        (&mut *ptr::addr_of_mut!(DUMP))
            .wanted(&mut *feo_m6fb_diagnostics.dump_left, fs)
            .into()
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m6fb_record(draw: &Draw, snapshot: i32) -> i32 {
    unsafe {
        if snapshot == 0 {
            draw.dump();
            1
        } else {
            (&mut *ptr::addr_of_mut!(CAPTURE)).record(draw)
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m6fb_clear(reset: i32) {
    unsafe {
        let capture = &mut *ptr::addr_of_mut!(CAPTURE);
        if reset != 0 {
            capture.clear_draw();
            *capture = Capture::new();
            *feo_m6fb_diagnostics.left = -1;
        } else {
            capture.pass.clear();
        }
        *feo_m6fb_diagnostics.pass_count = 0;
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m6fb_note(pd: Id, n: usize) {
    unsafe {
        let capture = &mut *ptr::addr_of_mut!(CAPTURE);
        let count = feo_m6fb_diagnostics.pass_count;
        capture.pass.clear();
        *count = 0;
        if !capture.init() || pd.is_null() {
            return;
        }
        let colors = send!(pd,c"colorAttachments";Id);
        for i in 0..n.min(8) {
            let a = send!(colors,c"objectAtIndexedSubscript:",usize=>i;Id);
            let t = send!(a,c"texture";Id);
            if t.is_null() {
                continue;
            }
            let level = send!(a,c"level";usize);
            let layer = if send!(t,c"textureType";usize) == 7 {
                send!(a,c"depthPlane";usize)
            } else {
                send!(a,c"slice";usize)
            };
            let target = (*feo_m6fb_diagnostics.targets).colors[i];
            let serial = target.as_ref().map_or(0, |t| t.serial);
            capture
                .pass
                .push(Image::new(t, i as i32, false, serial, level, layer));
        }
        *count = capture.pass.len() as i32;
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m6fb_source(t: Id, reg: i32, serial: u64, image: i32) {
    unsafe {
        let capture = &mut *ptr::addr_of_mut!(CAPTURE);
        if !t.is_null() && capture.sources.len() < 16 {
            capture
                .sources
                .push(Image::new(t, reg, image != 0, serial, 0, 0));
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m6fb_samp(reg: i32, sid: i32, sampler: *const Sampler) {
    unsafe {
        let capture = &mut *ptr::addr_of_mut!(CAPTURE);
        if !sampler.is_null() && capture.samplers < 16 {
            feo_m6fb_diagnostics
                .samplers
                .add(capture.samplers)
                .write(SamplerEntry {
                    reg,
                    sid,
                    sampler: *sampler,
                });
            capture.samplers += 1;
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m6fb_begin(fs: Text) -> i32 {
    unsafe {
        let capture = &mut *ptr::addr_of_mut!(CAPTURE);
        if !capture.init()
            || fs.is_null()
            || !CStr::from_ptr(fs)
                .to_bytes()
                .starts_with(&capture.key[..capture.prefix])
        {
            return 0;
        }
        capture.clear_draw();
        *feo_m6fb_diagnostics.watch = 1;
        1
    }
}

fn bytes_per_texel(format: usize, ordinary: usize) -> (usize, usize) {
    if ordinary != 0 {
        return (ordinary, 0);
    }
    match format as u32 {
        DEPTH16 => (2, 0),
        DEPTH32 => (4, 0),
        STENCIL | X32_STENCIL => (1, 0),
        DEPTH_STENCIL => (4, 1),
        _ => (0, 0),
    }
}
fn layer_count(ty: usize, depth: usize, layers: usize, level: usize) -> usize {
    match ty {
        7 => depth.wrapping_shr(level as u32).max(1),
        5 | 6 => layers.wrapping_mul(6),
        _ => layers,
    }
}
struct Readback {
    buffer: Owned,
    kind: &'static CStr,
    slot: i32,
    serial: u64,
    format: usize,
    swizzle: Swizzle,
    level: usize,
    layer: usize,
    width: usize,
    height: usize,
    row: usize,
    size: usize,
    path: [c_char; 1024],
}
impl Readback {
    unsafe fn encode(image: &Image, attachment: bool, directory: Text) -> Option<Self> {
        unsafe {
            let (serial, slot, format) = (image.serial, image.slot, image.format);
            let kind = if attachment {
                c"att"
            } else if image.image {
                c"img"
            } else {
                c"src"
            };
            let (root, level, layer) = root_texture(image.texture.0, image.level, image.layer);
            let storage = send!(root,c"storageMode";usize);
            let samples = send!(root,c"sampleCount";usize);
            let ty = send!(root,c"textureType";usize);
            let base = send!(root,c"pixelFormat";usize);
            if storage == 3 || samples > 1 || ty == 9 || feo_m6fb_block(base) != 0 {
                mlog!(
                    "[keysnap]   %s%d ser=%llu fmt=%lu skipped (storage=%lu samples=%lu type=%lu root_fmt=%lu)",
                    kind.as_ptr(),
                    slot,
                    serial,
                    format,
                    storage,
                    samples,
                    ty,
                    base
                );
                return None;
            }
            let (bpp, option) = bytes_per_texel(format, mtl_pf_bytes(format));
            let (root_bpp, root_option) = bytes_per_texel(base, mtl_pf_bytes(base));
            if bpp == 0 || (format != base && root_bpp != bpp) {
                mlog!(
                    "[keysnap]   %s%d ser=%llu fmt=%lu skipped (unsupported bpp %zu / root fmt %lu)",
                    kind.as_ptr(),
                    slot,
                    serial,
                    format,
                    bpp,
                    base
                );
                return None;
            }
            let levels = send!(root,c"mipmapLevelCount";usize);
            let max_layer = layer_count(
                ty,
                send!(root,c"depth";usize),
                send!(root,c"arrayLength";usize),
                level,
            );
            if level >= levels || layer >= max_layer {
                mlog!(
                    "[keysnap]   %s%d ser=%llu fmt=%lu skipped (lv=%lu/%lu sl=%lu/%lu)",
                    kind.as_ptr(),
                    slot,
                    serial,
                    format,
                    level,
                    levels,
                    layer,
                    max_layer
                );
                return None;
            }
            let width = send!(root,c"width";usize).wrapping_shr(level as u32).max(1);
            let height = if ty < 2 {
                1
            } else {
                send!(root,c"height";usize)
                    .wrapping_shr(level as u32)
                    .max(1)
            };
            let row = width.checked_mul(bpp)?;
            let size = row.checked_mul(height)?;
            let (slice, z) = if ty == 7 { (0, layer) } else { (layer, 0) };
            let buffer = Owned(feo_m6fb_encode(
                root,
                slice,
                level,
                z,
                width,
                height,
                row,
                size,
                option | root_option,
            ));
            if buffer.0.is_null() {
                mlog!(
                    "[RED] [keysnap] failed to allocate %zu-byte readback buffer",
                    size
                );
                return None;
            }
            let mut path = [0; 1024];
            let state = &feo_m6fb_diagnostics;
            let prefix = if attachment { c"" } else { c"_r" };
            snprintf(
                path.as_mut_ptr(),
                path.len(),
                c"%s/ks%d_F%llu_p%llu_%s%s%d_ser%llu_fmt%lu.raw".as_ptr(),
                directory,
                *state.seq,
                *state.frame,
                *state.pass,
                kind.as_ptr(),
                prefix.as_ptr(),
                slot,
                serial,
                format,
            );
            Some(Self {
                buffer,
                kind,
                slot,
                serial,
                format,
                swizzle: image.swizzle,
                level,
                layer,
                width,
                height,
                row,
                size,
                path,
            })
        }
    }

    unsafe fn write(&self) {
        unsafe {
            let bytes = send!(self.buffer.0,c"contents";*const u8);
            let file = fopen(self.path.as_ptr(), c"wb".as_ptr());
            if !file.is_null() {
                fprintf(
                    file,
                    c"%lu %lu %lu %zu\n".as_ptr(),
                    self.width,
                    self.height,
                    self.format,
                    self.row,
                );
                fwrite(bytes.cast(), 1, self.size, file);
                fclose(file);
            }
            let mut hex = [0i8; 64];
            let mut offset = 0;
            for (i, &byte) in items(bytes, self.size.min(16)).iter().enumerate() {
                let sep = if i == 0 { c"" } else { c" " };
                let n = snprintf(
                    hex.as_mut_ptr().add(offset),
                    hex.len() - offset,
                    c"%s%02x".as_ptr(),
                    sep.as_ptr(),
                    byte as u32,
                );
                if n <= 0 {
                    break;
                }
                offset += n as usize;
            }
            let [r, g, b, a] = self.swizzle.0;
            let status = if file.is_null() {
                c" (write failed)"
            } else {
                c""
            };
            mlog!(
                "[keysnap]   %s%d ser=%llu fmt=%lu %lux%lu lv=%lu sl=%lu swz=%d%d%d%d → %s%s; first bytes %s",
                self.kind.as_ptr(),
                self.slot,
                self.serial,
                self.format,
                self.width,
                self.height,
                self.level,
                self.layer,
                r as i32,
                g as i32,
                b as i32,
                a as i32,
                self.path.as_ptr(),
                status.as_ptr(),
                hex.as_ptr()
            );
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn ks_finish() {
    unsafe {
        *feo_m6fb_diagnostics.armed = 0;
        // Ending a pass and waiting for the GPU can both call ks_pass_clear.
        // Never keep a reference into CAPTURE alive across either operation.
        feo_m6fb_end();
        let (sources, attachments, path) = {
            let capture = &mut *ptr::addr_of_mut!(CAPTURE);
            (
                core::mem::take(&mut capture.sources),
                core::mem::take(&mut capture.attachments),
                capture.directory,
            )
        };
        mkdir(path.as_ptr().cast(), 0o755);
        let mut jobs = Vec::with_capacity(sources.len() + attachments.len());
        for (list, attachment) in [(&sources, false), (&attachments, true)] {
            for image in list {
                if let Some(job) = Readback::encode(image, attachment, path.as_ptr().cast()) {
                    jobs.push(job);
                }
            }
        }
        let count = jobs.len() as i32;
        let ok = feo_m6fb_wait(count);
        for job in jobs {
            if ok != 0 {
                job.write();
            }
            feo_m6fb_return(job.buffer.0, ok);
        }
        if ok == 0 && count != 0 {
            mlog!(
                "[RED] [keysnap] #%d GPU readback timed out; %d raw file(s) not written",
                *feo_m6fb_diagnostics.seq,
                count
            );
        }
        (&mut *ptr::addr_of_mut!(CAPTURE)).clear_draw();
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn ks_clear_draw() {
    unsafe {
        (&mut *ptr::addr_of_mut!(CAPTURE)).clear_draw();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linear_filter_includes_integer_lod_neighbor() {
        for i in 0..512 {
            let level = i % 16;
            let sampler = Sampler {
                min: 4,
                low: level as f32,
                high: level as f32,
                ..Default::default()
            };
            let levels = (i / 16) + 1;
            let high = level.min(levels - 1);
            assert_eq!(
                reach(&sampler, levels),
                Some([high, high, (level + 1).min(levels - 1)])
            );
        }
    }

    #[test]
    fn texel_center_tolerance_scales_with_target_width() {
        for shift in 0..=15 {
            let w = 1u32 << shift;
            let center = 1. / w as f32;
            assert!(at_center(center, w));
            let edge = 1. / (w as f32 * w as f32 * 256.);
            assert!(!at_center(center + edge, w));
            assert!(!at_center(center - edge, w));
            for invalid in [f32::INFINITY, f32::NEG_INFINITY, f32::NAN, 0., -1.] {
                assert!(!at_center(invalid, w));
            }
        }
        assert!(!at_center(1., 0));
    }

    #[test]
    fn unbounded_handles_decode_only_tagged_addresses() {
        for i in 0..1024u64 {
            let addr = i * 0x1000_0123;
            assert_eq!(handle_address(addr), addr);
            assert_eq!(handle_address(addr | (1 << 45)), addr << 4);
            assert_eq!(handle_address(addr | (1 << 63)), addr << 4);
        }
    }

    #[test]
    fn depth_and_stencil_views_keep_conservative_fallbacks() {
        for format in 0..512 {
            let (bytes, option) = bytes_per_texel(format, 0);
            let (planes, size, blit) = match format {
                250 => (1, 2, 0),
                252 => (1, 4, 0),
                253 | 261 => (2, 1, 0),
                260 => (1, 4, 1),
                _ => (3, 0, 0),
            };
            assert_eq!(feo_m6fb_planes(format as u32, 0), planes);
            assert_eq!(feo_m6fb_planes(format as u32, 1), 0);
            assert_eq!((bytes, option), (size, blit));
            assert_eq!(bytes_per_texel(format, 8), (8, 0));
        }
    }

    #[test]
    fn readback_dimensions_distinguish_cube_and_volume_layers() {
        for i in 1..=512 {
            let level = i % 11;
            assert_eq!(layer_count(2, 1, i, level), i);
            assert_eq!(layer_count(5, 1, i, level), 6 * i);
            assert_eq!(layer_count(6, 1, i, level), 6 * i);
            assert_eq!(layer_count(7, i, 1, level), (i >> level).max(1));
        }
    }

    #[test]
    fn slots_held_by_a_draw_are_not_evicted() {
        let mut slots: [Entry; 8] = unsafe { core::mem::zeroed() };
        let key = Key {
            serial: 91,
            root: ptr::null_mut(),
            level: 0,
            layer: 0,
        };
        let epoch = Epoch {
            bar: 2,
            tex_bar: 2,
            submission: 4,
            draw: 12,
        };
        for slot in &mut slots {
            slot.draw = 12;
        }
        assert!(matches!(
            select(&mut slots, &epoch, &key, false, false, false, |_| false),
            Selection::Held
        ));
        slots[5].draw = 11;
        assert!(matches!(
            select(&mut slots, &epoch, &key, false, false, false, |_| false),
            Selection::Copy(5, true)
        ));
    }

    #[test]
    fn invalidation_only_resolves_aliases_for_active_submissions() {
        let mut slots: [Entry; 8] = unsafe { core::mem::zeroed() };
        let mut split = 0;
        let mut root = ptr::null_mut();
        invalidate(&mut slots, &mut split, 0, &mut root, 5, 1, || {
            panic!("no active aliases")
        });
        let shared = ptr::dangling_mut();
        for (i, e) in slots.iter_mut().enumerate() {
            e.serial = (i + 10) as u64;
            e.submission = (i % 2) as u64;
            e.root = shared;
        }
        split = 20;
        root = shared;
        invalidate(&mut slots, &mut split, 1, &mut root, 1, 11, || shared);
        assert_eq!(split, 0);
        assert!(root.is_null());
        for (i, e) in slots.iter().enumerate() {
            assert_eq!(e.tex_bar == u64::MAX, i % 2 == 1);
        }
    }

    #[test]
    fn capture_settings_preserve_prefix_limits_and_error_cases() {
        for input in [
            b"".as_slice(),
            b"no-directory",
            b"key:",
            b":path",
            b":3:1:path",
        ] {
            assert!(Capture::new().parse(input).is_err());
        }
        let mut c = Capture::new();
        assert_eq!(c.parse(b"abc::0:path"), Ok(1));
        assert_eq!(c.prefix, 3);
        assert_eq!(c.format, 0);
        assert_eq!(
            c.parse(b"012345678901234567890123:0xFA:112:destination"),
            Ok(112)
        );
        assert_eq!(c.prefix, 23);
        assert_eq!(c.format, 250);
    }
}
