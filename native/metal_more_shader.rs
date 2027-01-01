// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Shader startup, descriptor freshness and scratch allocation.
//! The renderer holds g_rmu while using the descriptor registry. Borrowed
//! views live through that lock, including any package lookup or cache hit.
use crate::metal_library::{Id, Owned, objc_getClass, objc_msgSend, sel_registerName, send};
use core::{
    ffi::{c_char, c_void},
    mem::{MaybeUninit, offset_of},
    ptr::null_mut,
    sync::atomic::{
        AtomicI32, AtomicI64, AtomicU32, AtomicU64,
        Ordering::{Acquire, Relaxed, SeqCst},
    },
};

type Ref = *const c_void;
type Text = *const c_char;
type Bytes<const N: usize> = [MaybeUninit<u8>; N];

#[repr(C)]
struct Startup {
    map: *const Id,
    routes: Ref,
    game: unsafe extern "C" fn() -> Text,
    chain: unsafe extern "C" fn() -> Text,
    warm: unsafe extern "C" fn(),
}
unsafe extern "C" {
    static feo_shader_startup: Startup;
    fn feo_m3_routes_read(routes: Ref, game: Text, chain: Text);
    fn os_unfair_lock_lock(lock: *mut u32);
    fn os_unfair_lock_unlock(lock: *mut u32);
    fn dm_log(format: Text, ...);
    fn getenv(name: Text) -> *mut c_char;
    fn strtol(value: Text, end: *mut *mut c_char, base: i32) -> i64;
    fn atoi(value: Text) -> i32;
}

#[unsafe(no_mangle)]
#[inline(never)]
unsafe extern "C" fn shmap_read() {
    unsafe {
        let s = &feo_shader_startup;
        if (*s.map).is_null() {
            feo_m3_routes_read(s.routes, (s.game)(), (s.chain)());
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn shmap_read_once() {
    // Game-side prefetch can race the submitter. Keep Apple's priority
    // inheritance and publish the populated index when unlocking.
    static mut LOCK: u32 = 0;
    static mut READ: bool = false;
    unsafe {
        let lock = &raw mut LOCK;
        os_unfair_lock_lock(lock);
        if !READ {
            READ = true;
            shmap_read();
        }
        os_unfair_lock_unlock(lock);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_shader_warm() {
    // Warm-up recursively prebuilds programs. Publish the flag first and
    // never hold the startup lock while invoking the compiler.
    static WARMED: AtomicI32 = AtomicI32::new(0);
    unsafe {
        shmap_read_once();
        if WARMED.load(Relaxed) == 0 && WARMED.swap(1, Relaxed) == 0 {
            (feo_shader_startup.warm)();
        }
    }
}

#[repr(C)]
struct Texture {
    _magic: u32,
    target: i32,
    _descriptor: Bytes<40>,
    size: u64,
    _layout: Bytes<32>,
    mem: u64,
    pool: Ref,
    _offset: Bytes<16>,
    serial: u64,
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
    epoch: u64,
    dirty: u64,
    generation: u64,
    pixel: u32,
    used: u32,
    kind: u8,
    _properties: Bytes<7>,
    texture: Texture,
    _params: Bytes<40>,
    stamp: u64,
    _layers: Bytes<152>,
    image: Id,
    source: Id,
    _rows: Bytes<72>,
    retired: i32,
    _visibility: Bytes<54>,
    sampled: u8,
    _sampling: Bytes<29>,
    used_submission: u64,
}
#[repr(C)]
struct Registry {
    entries: *const *mut Entry,
    count: *const i32,
    walking: *const i32,
    now: *const u32,
    submission: *const u64,
    retired: *mut u64,
    clean: *mut u64,
    compressed: *const AtomicU32,
    sparse_key: Ref,
    epoch: unsafe extern "C" fn() -> u64,
    resolve: unsafe extern "C" fn(i32) -> Id,
    indexed: unsafe extern "C" fn(Id, *const u64, i32) -> i32,
    valid: unsafe extern "C" fn(Id) -> i32,
    owner: unsafe extern "C" fn(Id, *mut u64) -> Id,
    track: unsafe extern "C" fn(Id, u64, u64),
}
const _: () = {
    assert!(size_of::<Startup>() == 40 && size_of::<Registry>() == 120);
    assert!(
        size_of::<Texture>() == 128
            && offset_of!(Texture, mem) == 88
            && offset_of!(Texture, size) == 48
    );
    assert!(size_of::<Entry>() == 600 && offset_of!(Entry, texture) == 88);
    assert!(offset_of!(Entry, stamp) == 256 && offset_of!(Entry, image) == 416);
    assert!(
        offset_of!(Entry, retired) == 504
            && offset_of!(Entry, sampled) == 562
            && offset_of!(Entry, used_submission) == 592
    );
};

unsafe extern "C" {
    static feo_shader_registry: Registry;
    fn own_peek_ref(serial: u64) -> Ref;
    fn objc_getAssociatedObject(object: Id, key: Ref) -> Id;
    fn objc_retain(object: Id) -> Id;
    fn objc_autorelease(object: Id) -> Id;
    fn nvn_dirty_now() -> u64;
    fn nvn_dirty_span_gen(span: Id) -> u64;
    fn nvn_dirty_sparse_writes() -> u64;
    fn nvn_sparse_gen() -> u64;
    fn nvn_sparse_since(pool: Ref, addr: u64, len: u64, generation: u64, stamp: u64) -> i32;
    fn treg_sampled_pkg_add(index: i32);
    fn treg_sampled_pkg_del(index: i32);
    fn vc_get(base: Id, key: Ref) -> Id;
    fn vc_set_get(set: Ref, key: Ref) -> Id;
}
unsafe extern "C-unwind" {
    fn feo_m3_put(base: u64, pool: Ref, key: Ref, view: Id, slot: *mut Id) -> i32;
}

// All accessed fields are public ivars. Link against their non-fragile
// offsets so a class extension doesn't silently change this ABI.
macro_rules! fields {
    ($name:ident,$class:literal,$($field:ident:$ty:ty),+ $(,)?) => {
        #[derive(Copy,Clone)]
        struct $name(Id);
        impl $name {
            $(
                #[inline]
                unsafe fn $field(self) -> *mut $ty {
                    unsafe extern "C" {
                        #[link_name=concat!("OBJC_IVAR_$_",$class,".",stringify!($field))]
                        static OFFSET: i32;
                    }
                    unsafe {self.0.byte_offset(OFFSET as isize).cast()}
                }
            )+
        }
    };
}
fields!(Package,"NvPkg",tex:Id,twin:Id,view:Id,tex_views:Id,sample_views:Id,stamp:u64,
    vgen:u64,vseen:u64,wseen:u64,size:u64,movie_gen:u64,mem:u64,pool:Ref,span:Id,sparse:i32,sp_untracked:u8,ps:Id);
fields!(Sparse,"NvSparse",gpu:i32,stamp:u64);
fields!(Buffer,"NvSparseTbuf",sp_untracked:u8,mapped_end:u64,stamp:u64);
fields!(Family,"NvImageHeap",valid_wh:AtomicU64,compressed:u8);

// Mirror the strong local in the renderer. own_peek_ref releases the
// owner-table lock before returning its borrowed result.
unsafe fn peek(serial: u64) -> Owned {
    unsafe { Owned(objc_retain(own_peek_ref(serial).cast_mut())) }
}

impl Package {
    unsafe fn check(object: Id) -> Option<Self> {
        unsafe {
            let class = objc_getClass(c"NvPkg".as_ptr());
            send!(object,c"isKindOfClass:",Id=>class;bool).then_some(Self(object))
        }
    }

    unsafe fn views(self, base: Id) -> *mut Id {
        unsafe {
            if self.0.is_null() {
                return null_mut();
            }
            if base == *self.tex() || base == *self.twin() {
                self.tex_views()
            } else if base == *self.view() {
                self.sample_views()
            } else {
                null_mut()
            }
        }
    }

    unsafe fn changed(self, t: &Texture, pages: i32, blocks: *const u64, n: i32) -> bool {
        unsafe {
            let sparse = Sparse(*self.ps());
            if !sparse.0.is_null() {
                if *sparse.gpu() != 0 {
                    return false;
                }
                return if pages < 0 {
                    nvn_sparse_since(t.pool, t.mem, t.size, u64::MAX, *sparse.stamp()) != 0
                } else {
                    n != 0 && (feo_shader_registry.indexed)(sparse.0, blocks, n) != 0
                };
            }
            if *self.sp_untracked() != 0 {
                return true;
            }
            let exact = *self.sparse() != 0
                && *self.pool() == t.pool
                && *self.mem() == t.mem
                && *self.size() == t.size;
            let writes = nvn_dirty_sparse_writes();
            let generation = nvn_sparse_gen();
            if nvn_sparse_since(t.pool, t.mem, t.size, *self.vgen(), *self.stamp()) != 0 {
                // The dirty log can become visible before the write count.
                // Prevent equality from skipping the next check.
                *self.wseen() = u64::MAX;
                return true;
            }
            if exact {
                *self.vseen() = generation;
                *self.wseen() = writes;
                let clean = feo_shader_registry.clean;
                *clean = (*clean).wrapping_add(1);
            }
            false
        }
    }
}

#[unsafe(no_mangle)]
#[inline(never)]
unsafe extern "C" fn feo_registry_physical(
    entry: *const Entry,
    pages: i32,
    blocks: *const u64,
    n: i32,
) -> i32 {
    unsafe {
        let t = &(*entry).texture;
        if t.target == 10 {
            let mut root = (*entry).view;
            loop {
                let parent = send!(root,c"parentTexture";Id);
                if parent.is_null() {
                    break;
                }
                root = parent;
            }
            let association = Owned(objc_retain(objc_getAssociatedObject(
                root,
                feo_shader_registry.sparse_key,
            )));
            let buffer = Buffer(association.0);
            return i32::from(
                !buffer.0.is_null()
                    && (*buffer.sp_untracked() != 0
                        || nvn_sparse_since(
                            t.pool,
                            t.mem,
                            *buffer.mapped_end(),
                            u64::MAX,
                            *buffer.stamp(),
                        ) != 0),
            );
        }
        let object = peek(t.serial);
        match Package::check(object.0) {
            Some(p) => p.changed(t, pages, blocks, n).into(),
            None => object.0.is_null().into(),
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn vc_get_registered(base: Id, key: Ref, serial: u64, owner: *mut Id) -> Id {
    unsafe {
        let v = vc_get(base, key);
        if !v.is_null() {
            return v;
        }
        let object = peek(serial);
        let Some(pkg) = Package::check(object.0) else {
            return null_mut();
        };
        // NvPkg ** is __autoreleasing. Its caller may keep the owner across
        // a view allocation before passing it back to vc_put_registered.
        *owner = objc_autorelease(objc_retain(pkg.0));
        let slot = pkg.views(base);
        if slot.is_null() {
            null_mut()
        } else {
            vc_set_get(*slot, key)
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn vc_put_registered(
    base: Id,
    pool: Ref,
    key: Ref,
    view: Id,
    pkg: Id,
) -> i32 {
    unsafe { feo_m3_put(base as u64, pool, key, view, Package(pkg).views(base)) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn treg_pkg_stamp(entry: *mut Entry, base: Id) {
    unsafe {
        (*entry).span = null_mut();
        let owner = ((*entry).packaged != 0).then(|| peek((*entry).texture.serial));
        if let Some(object) = owner
            && let Some(pkg) = Package::check(object.0)
            && *pkg.sparse() == 0
            && (*pkg.tex() == base || *pkg.twin() == base)
        {
            if !(*pkg.span()).is_null() {
                (*entry).span = *pkg.span();
                (*entry).stamp = *pkg.stamp();
            } else if *pkg.movie_gen() == 0 {
                (*entry).dirty = u64::MAX;
            }
        }
        if (*entry).sampled != 0 {
            let index = entry.offset_from(*feo_shader_registry.entries) as i32;
            if (*entry).packaged == 0 {
                treg_sampled_pkg_del(index);
            } else {
                treg_sampled_pkg_add(index);
            }
        }
    }
}

impl Registry {
    #[inline]
    unsafe fn entry(&self, index: i32) -> *mut Entry {
        unsafe {
            if index < 0 || index >= *self.count {
                null_mut()
            } else {
                (*self.entries).add(index as usize)
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn treg_view_fresh(entry: *const Entry) -> i32 {
    unsafe {
        let e = &*entry;
        i32::from(
            e.packaged == 0
                || if e.span.is_null() {
                    e.dirty == nvn_dirty_now()
                } else {
                    e.generation == nvn_dirty_span_gen(e.span)
                },
        )
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn tex_fast(index: i32) -> Id {
    unsafe {
        let r = &feo_shader_registry;
        // Synchronization can invalidate cached views. Resolve the slot only
        // after taking the epoch, including for negative descriptor IDs.
        let epoch = (r.epoch)();
        let p = r.entry(index);
        if p.is_null()
            || (*p).ok == 0
            || (*p).view.is_null()
            || (*p).epoch != epoch
            || treg_view_fresh(p) == 0
        {
            return (r.resolve)(index);
        }
        if *r.walking == 0 {
            (*p).used = *r.now;
            if (*p).retired != 0 {
                (*p).used_submission = *r.submission;
                *r.retired = *r.submission;
            }
        }
        (*p).view
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn tex_fast_rid_meta(
    index: i32,
    out: *mut Id,
    kind: *mut u8,
    pixel: *mut u32,
) -> u64 {
    unsafe {
        let view = tex_fast(index);
        if !out.is_null() {
            *out = view;
        }
        if view.is_null() {
            return 0;
        }
        let p = (*feo_shader_registry.entries).add(index as usize);
        if !kind.is_null() {
            *kind = (*p).kind;
        }
        if !pixel.is_null() {
            *pixel = (*p).pixel;
        }
        (*p).rid
    }
}

impl Family {
    unsafe fn valid(self, size: u64) -> bool {
        unsafe { self.0.is_null() || (*self.valid_wh()).load(Acquire) == size }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn treg_fam_valid(index: i32, texture: Id) -> i32 {
    unsafe {
        let r = &feo_shader_registry;
        let p = r.entry(index);
        if !p.is_null()
            && ((*p).view == texture || ((*p).image == texture && (*p).source == (*p).view))
        {
            return Family((*p).family).valid((*p).geometry).into();
        }
        (r.valid)(texture)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn treg_fam_pool_ok(index: i32, texture: Id, serial: u64) -> i32 {
    unsafe {
        let r = &feo_shader_registry;
        let p = r.entry(index);
        let mut size = 0;
        let family = if !p.is_null() && (*p).view == texture {
            if (*p).family.is_null() {
                return 1;
            }
            size = (*p).geometry;
            Family((*p).family)
        } else {
            if (*r.compressed).load(Relaxed) == 0 {
                return 1;
            }
            let f = Family((r.owner)(texture, &mut size));
            if f.0.is_null() || *f.compressed() == 0 {
                return 1;
            }
            f
        };
        (r.track)(family.0, serial, size);
        family.valid(size).into()
    }
}

#[unsafe(no_mangle)]
extern "C" fn ttype(target: i32, fallback: i32) -> usize {
    // Both one-dimensional targets use one-row 2D allocations.
    const TYPES: [usize; 10] = [2, 2, 7, 3, 3, 4, 8, 2, 5, 6];
    TYPES
        .get(target as usize)
        .copied()
        .unwrap_or(fallback as usize)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn treg_log_want() -> i32 {
    static WANT: AtomicI32 = AtomicI32::new(-2);
    let mut want = WANT.load(Relaxed);
    if want == -2 {
        unsafe {
            let e = getenv(c"DM_NVN_TREG_ID".as_ptr());
            want = if e.is_null() { -1 } else { atoi(e) };
            WANT.store(want, Relaxed);
        }
    }
    want
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_shader_alignment(alignment: usize) -> usize {
    static VALUE: AtomicI64 = AtomicI64::new(-1);
    let mut value = VALUE.load(Relaxed);
    if value < 0 {
        unsafe {
            let e = getenv(c"DM_TBUF_ALIGN".as_ptr());
            value = if e.is_null() || *e == 0 {
                0
            } else {
                strtol(e, null_mut(), 0).max(0)
            };
            VALUE.store(value, Relaxed);
        }
    }
    alignment.max(value as usize)
}

#[repr(C)]
struct Scratch {
    device: *const Id,
    made: *const AtomicU64,
    live: *const AtomicU64,
    bytes: *const AtomicU64,
    freed: *const AtomicU64,
    freed_bytes: *const AtomicU64,
    private_made: *mut u64,
    private_bytes: *const AtomicU64,
    line: i32,
}
#[repr(C)]
struct Arena {
    buffer: Id,
    cpu: Id,
    gpu: u64,
    used: usize,
    length: usize,
    fence: u64,
}
#[repr(C)]
struct Defaults {
    device: *const Id,
    states: [*mut Id; 2],
    ids: [*mut u64; 2],
    view: *mut Id,
}
const _: () = {
    assert!(size_of::<Scratch>() == 72 && size_of::<Arena>() == 48 && size_of::<Defaults>() == 48);
};
unsafe extern "C" {
    static feo_shader_scratch: Scratch;
    static feo_shader_defaults: Defaults;
    fn res_add_at(object: Id, line: i32);
    fn res_remove(object: Id);
    fn feo_default_sampler(device: Id, rect: i32, rid: *mut u64) -> Id;
    fn objc_storeStrong(slot: *mut Id, object: Id);
}

unsafe fn default_sampler(rect: bool) -> Id {
    unsafe {
        let d = &feo_shader_defaults;
        let i = usize::from(rect);
        let slot = d.states[i];
        if (*slot).is_null() {
            let created = Owned(feo_default_sampler(*d.device, rect.into(), d.ids[i]));
            objc_storeStrong(slot, created.0);
            if !rect {
                *d.view = *slot;
            }
        }
        *slot
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn samp_pool_zero() -> Id {
    unsafe { default_sampler(false) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn samp_pool_zero_u() -> Id {
    unsafe { default_sampler(true) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_arena_create(len: usize, minimum: usize, private: i32) -> Arena {
    static LOGGED: AtomicU64 = AtomicU64::new(0);
    unsafe {
        let s = &feo_shader_scratch;
        let private = private != 0;
        let options = if private { 32 } else { 0 };
        // Transfer the +1 directly to the arena. Both CPU and private
        // allocations stay resident until trimming or a renderer teardown.
        let b = send!(*s.device,c"newBufferWithLength:options:",usize=>len,usize=>options;Id);
        if b.is_null() {
            let kind = if private { c"geometry" } else { c"frame" };
            dm_log(
                c"[dm] [nvn-mtl] FATAL cannot allocate %zu bytes of %s scratch".as_ptr(),
                minimum,
                kind.as_ptr(),
            );
            std::process::abort();
        }
        res_add_at(b, s.line);
        let length = send!(b,c"length";usize);
        let cpu = if private {
            *s.private_made = (*s.private_made).wrapping_add(1);
            let total = (*s.private_bytes)
                .fetch_add(length as u64, Relaxed)
                .wrapping_add(length as u64);
            if LOGGED.fetch_add(1, Relaxed) < 8 {
                dm_log(
                    c"[dm] [nvn-mtl] geometry scratch block %llu: %zu MB (%llu MB in all)".as_ptr(),
                    *s.private_made,
                    length >> 20,
                    total >> 20,
                );
            }
            null_mut()
        } else {
            (*s.made).fetch_add(1, SeqCst);
            (*s.live).fetch_add(1, SeqCst);
            (*s.bytes).fetch_add(length as u64, SeqCst);
            send!(b,c"contents";Id)
        };
        Arena {
            buffer: b,
            cpu,
            gpu: send!(b,c"gpuAddress";u64),
            used: 0,
            length,
            fence: 0,
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_arena_retire(raw: Id, length: usize, private: i32, trim: i32) {
    let b = Owned(raw);
    if trim == 0 {
        return;
    }
    unsafe {
        let s = &feo_shader_scratch;
        res_remove(b.0);
        if private != 0 {
            (*s.private_bytes).fetch_sub(length as u64, Relaxed);
        } else {
            (*s.live).fetch_sub(1, SeqCst);
            (*s.bytes).fetch_sub(length as u64, SeqCst);
            (*s.freed).fetch_add(1, SeqCst);
            (*s.freed_bytes).fetch_add(length as u64, SeqCst);
        }
    }
}
