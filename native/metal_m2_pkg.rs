// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Packaged Metal textures, replay ownership, dirty-page snapshots and usage.
//! Resolve NvPkg ivar offsets from the runtime, independent of the ISA layout.
//! Keep the Objective-C runtime in charge of weak references and strong stores.
//! The serial lock protects the two-level sharing table, while uploads, spare
//! retirement, snapshots and view replacement stay on the submit thread.
use crate::{
    formats::nvn_fmt_to_mtl,
    layout::{TexDesc, TexLayout, nvn_tex_level_offset},
    metal_helpers::{Map, nvn_hm_del, nvn_hm_get, nvn_hm_put},
    metal_library::{Id, Owned, objc_getClass, objc_msgSend, sel_registerName, send},
};
use core::{
    cell::Cell,
    ffi::{CStr, c_char, c_void},
    mem::{MaybeUninit, offset_of},
    ptr::{self, null_mut},
    sync::atomic::{
        AtomicBool, AtomicI32, AtomicU8, AtomicU64,
        Ordering::{Acquire, Relaxed, Release, SeqCst},
    },
};
use std::sync::OnceLock;

type Ref = *const c_void;
const NIL: Id = null_mut();
const BUFFER: i32 = 10;
const SPARSE: i32 = 0x20;
const IMAGE: i32 = 4;
const WRITE: usize = 2;
const ATOMIC: usize = 32;
const VIEW: usize = 16;
const PRIVATE: usize = 2;

#[repr(C)]
struct Pool {
    magic: u32,
    flags: u32,
}

#[repr(C)]
struct Texture {
    magic: u32,
    d: TexDesc,
    has_layout: u8,
    swizzle: [MaybeUninit<u8>; 3],
    layout: TexLayout,
    mem: *const u8,
    pool: *const Pool,
    off: i64,
    package: [MaybeUninit<u8>; 8],
    serial: u64,
}

#[repr(C)]
struct Alias {
    pool: u64,
    off: i64,
    d: TexDesc,
}

#[repr(C)]
struct Entry {
    texture: Texture,
    links: [Id; 4],
}

const _: () = {
    assert!(size_of::<Alias>() == 56);
    assert!(size_of::<Texture>() == 128 && offset_of!(Texture, mem) == 88);
    assert!(size_of::<Entry>() == 160);
};

unsafe extern "C" {
    fn objc_retain(obj: Id) -> Id;
    fn objc_release(obj: Id);
    fn objc_autorelease(obj: Id) -> Id;
    fn objc_storeStrong(slot: *mut Id, obj: Id);
    fn objc_autoreleasePoolPush() -> Id;
    fn objc_autoreleasePoolPop(pool: Id);
    fn object_getClass(obj: Id) -> Id;
    fn dm_log(format: *const c_char, ...);
    fn getenv(name: *const c_char) -> *mut c_char;
    fn atoi(s: *const c_char) -> i32;
    fn calloc(count: usize, len: usize) -> *mut u8;
    fn malloc(len: usize) -> Id;
    fn free(p: Id);
    static mut g_smu: u32;
    fn os_unfair_lock_lock(lock: *mut u32);
    fn os_unfair_lock_unlock(lock: *mut u32);
    fn feo_pkg_protocol() -> Id;
    fn feo_pkg_device() -> Id;
    fn feo_pkg_resident(obj: Id);
    fn feo_pkg_once(key: u32) -> i32;
}

// Do not borrow the owner tables through Rust references. The existing
// nvn_owner entries and the driver are allowed to mutate them under g_smu.
fn with_owner<R>(body: impl FnOnce() -> R) -> R {
    unsafe {
        os_unfair_lock_lock(&raw mut g_smu);
    }
    let result = body();
    unsafe {
        os_unfair_lock_unlock(&raw mut g_smu);
    }
    result
}

struct Autopool(Id);
impl Autopool {
    fn push() -> Self {
        Self(unsafe { objc_autoreleasePoolPush() })
    }
}
impl Drop for Autopool {
    fn drop(&mut self) {
        unsafe { objc_autoreleasePoolPop(self.0) }
    }
}

macro_rules! log {
    ($fmt:literal $(,$arg:expr)* $(,)?) => {
        dm_log(concat!("[dm] [nvn-mtl] ",$fmt,"\0").as_ptr().cast() $(,$arg)*)
    }
}
macro_rules! warn {
    ($key:literal,$fmt:literal $(,$arg:expr)* $(,)?) => {
        if feo_pkg_once($key)!=0 {
            dm_log(concat!("[dm] [nvn-mtl] [RED] ",$fmt,"\0").as_ptr().cast() $(,$arg)*)
        }
    }
}

// The hot lookup caches only runtime classes. The caller keeps the instance
// alive. Individual cells allow a nested lookup during conformsToProtocol:.
thread_local! {
    static TYPES:[Cell<(Id,bool)>;8]=const{[const{Cell::new((NIL,false))};8]};
    static NEXT:Cell<usize>=const{Cell::new(0)};
}

#[unsafe(no_mangle)]
unsafe extern "C" fn obj_is_tex(obj: Id) -> bool {
    if obj.is_null() {
        return false;
    }
    unsafe {
        let class = object_getClass(obj);
        TYPES.with(|entries| {
            for cell in entries {
                let (seen, yes) = cell.get();
                if seen == class {
                    return yes;
                }
            }
            let yes = send!(obj,c"conformsToProtocol:",Id=>feo_pkg_protocol();bool);
            let slot = NEXT.get();
            NEXT.set((slot + 1) & 7);
            entries[slot].set((class, yes));
            yes
        })
    }
}

unsafe extern "C" {
    fn family_shape(t: *const c_void) -> i32;
    fn movie_tex_reinit(t: *const Texture);
    fn own_tex_live_put_locked(t: *const Texture);
    static g_images: [*mut Map; 3];
    fn feo_tile_image_put(tables: *const [*mut Map; 3], entry: *mut Entry);
    fn feo_tile_image_drop(tables: *const [*mut Map; 3], pool: Ref);
    fn feo_pkg_virtual(serial: u64, pool: *const Pool, lo: usize, hi: usize);
    fn mtl_vtouch_add(mem: Ref, len: u64);
    fn dm_gl_retain_texture_2d(name: u32) -> Id;
    fn tex_put(serial: u64, tex: Id);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_tex_init(t: &Texture) {
    if t.serial == 0 {
        return;
    }
    unsafe {
        movie_tex_reinit(t);
        let entry = if family_shape(ptr::from_ref(t).cast()) != 0 {
            let entry = calloc(1, size_of::<Entry>()).cast::<Entry>();
            if !entry.is_null() {
                ptr::copy_nonoverlapping(t, &raw mut (*entry).texture, 1);
            }
            entry
        } else {
            null_mut()
        };
        with_owner(|| {
            own_tex_live_put_locked(t);
            if !entry.is_null() {
                feo_tile_image_put(&raw const g_images, entry);
            }
        });
        if !t.pool.is_null()
            && (*t.pool).flags & 0x100 == 0
            && !t.mem.is_null()
            && t.layout.size != 0
        {
            if t.d.target != BUFFER && t.d.flags & 0x50 == 0 {
                let lo = t.mem as usize;
                feo_pkg_virtual(
                    t.serial,
                    t.pool,
                    lo,
                    lo.wrapping_add(t.layout.size as usize),
                );
            } else {
                mtl_vtouch_add(t.mem.cast(), t.layout.size);
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_tex_init_gl(t: *mut Texture, name: u32) -> i32 {
    let _pool = Autopool::push();
    unsafe {
        let texture = Owned(dm_gl_retain_texture_2d(name));
        let pf = send!(texture.0,c"pixelFormat";usize);
        let format = match pf {
            70 => 0x25,
            71 => 0x38,
            10 => 1,
            30 => 0x0d,
            _ => {
                log!(
                    "[RED] NVN texture import: unsupported GL texture %u (Metal format %lu)",
                    name,
                    pf
                );
                return 0;
            }
        };
        (*t).d = TexDesc {
            target: 1,
            format,
            width: send!(texture.0,c"width";usize) as u32,
            height: send!(texture.0,c"height";usize) as u32,
            depth: 1,
            levels: send!(texture.0,c"mipmapLevelCount";usize) as u32,
            ..TexDesc::default()
        };
        mtl_tex_init(&*t);
        feo_pkg_resident(texture.0);
        tex_put((*t).serial, texture.0);
        1
    }
}

unsafe extern "C" {
    fn tex_need_pfv(base: usize, view: usize) -> i32;
    fn own_view_mark_direct(obj: Id);
    fn feo_pkg_unref(obj: Id);
}

unsafe extern "C" {
    fn objc_storeWeak(slot: *mut Id, object: Id) -> Id;
    fn objc_loadWeakRetained(slot: *mut Id) -> Id;
    fn nvn_sparse_pool(pool: Ref) -> i32;
    fn feo_pkg_views_free(views: Id);
    fn own_hook_frame() -> u64;
    fn feo_pkg_submission() -> u64;
    fn own_holds_locked(obj: Id) -> i32;
}

// Use the runtime's non-fragile offsets, the same symbols that Clang
// references for these @public ivars. A raw pointer to the requested slot
// avoids borrowing an entire package across callbacks. Strong and weak
// stores go through the runtime, and ARC runs the final ivar destructors.
macro_rules! objc_fields {
    ($class:ident, $( $name:ident : $ty:ty ),+ $(,)?) => {
        #[derive(Clone, Copy)]
        struct $class { raw: Id }
        impl $class {
            fn class() -> Id {
                unsafe extern "C" {
                    #[link_name = concat!("OBJC_CLASS_$_", stringify!($class))]
                    static CLASS: u8;
                }
                (&raw const CLASS).cast_mut().cast()
            }
            $(fn $name(self) -> *mut $ty {
                unsafe extern "C" {
                    #[link_name = concat!("OBJC_IVAR_$_", stringify!($class), ".", stringify!($name))]
                    static OFFSET: u32;
                }
                self.raw.wrapping_byte_add(unsafe { OFFSET } as usize).cast()
            })+
        }
    }
}

objc_fields! {
    NvPkg,
    tex: Id, spare: Id, view: Id, twin: Id, tex_views: Id, sample_views: Id,
    stamp: u64, hash: u64, spare_t: u64, span: Ref, sparse: i32, vbase: i32,
    retired: u8, edge: [*mut u8; 2], edge_n: [u32; 2], stored: u32, ps: Id,
    eb: Id, ph: *mut u64, up_frame: u64, up_sub: u64, nph: u32, missed: u32, wt_t: Id,
}
objc_fields! { NvPkgRef, pkg: Id }
objc_fields! {
    NvTexMeta,
    mem: usize, guest_bytes: u64, pool_flags: u32, nvn_format: u32,
    kind:u8, has_layout:u8, sparse_pool:u8, sparse_gpu:u8,
}

unsafe fn is_package(obj: Id) -> bool {
    unsafe { !obj.is_null() && send!(obj,c"isKindOfClass:",Id=>NvPkg::class();bool) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn own_hook_drop(obj: Id, keep: i32) {
    unsafe {
        if keep != 0 {
            feo_pkg_unref(obj);
        } else {
            if is_package(obj) && own_holds_locked(obj) == 0 {
                *NvPkg { raw: obj }.retired() = 1;
            }
            feo_pkg_release(obj);
        }
    }
}

// Called by -dealloc before ARC releases the package's strong ivars. The
// submission queue independently retains the resources until the fence.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_pkg_destroy(raw: Id) {
    unsafe {
        let pkg = NvPkg { raw };
        feo_pkg_views_free(*pkg.tex_views());
        feo_pkg_views_free(*pkg.sample_views());
        feo_pkg_release(*pkg.tex());
        for slot in [pkg.view(), pkg.twin()] {
            if !(*slot).is_null() {
                feo_pkg_unref(*slot);
            }
        }
        feo_pkg_release(*pkg.spare());
        if (*pkg.eb()).is_null() {
            pkg.snapshot().clear();
        } else {
            feo_pkg_release(*pkg.eb());
        }
        free((*pkg.ph()).cast());
        free(*pkg.wt_t());
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn pkg_replace_texture(raw: Id, texture: Id) {
    unsafe {
        let pkg = NvPkg { raw };
        if *pkg.tex() == texture {
            return;
        }
        for slot in [pkg.tex_views(), pkg.sample_views()] {
            feo_pkg_views_free(*slot);
            *slot = NIL;
        }
        if !(*pkg.twin()).is_null() {
            feo_pkg_unref(*pkg.twin());
            objc_storeStrong(pkg.twin(), NIL);
        }
        objc_storeStrong(pkg.tex(), texture);
    }
}

// The submit thread caches one linear/sRGB twin. Off thread, skip the
// mutable cache and make a one-use view only for an owning caller.
#[unsafe(no_mangle)]
unsafe extern "C" fn pkg_tex_for_fmt(raw: Id, format: i32, off: i32, owns: i32) -> Id {
    if raw.is_null() {
        return NIL;
    }
    let mut pf = 0;
    unsafe {
        let pkg = NvPkg { raw };
        if !(*pkg.ps()).is_null() {
            return *pkg.tex();
        }
        let base = if (*pkg.view()).is_null() {
            *pkg.tex()
        } else {
            *pkg.view()
        };
        let twin = pkg.twin();
        if base.is_null()
            || (off != 0 && owns == 0)
            || nvn_fmt_to_mtl(format, &mut pf, null_mut()) == 0
            || pf == 0
        {
            return base;
        }
        let want = pf as usize;
        let actual = send!(base,c"pixelFormat";usize);
        if actual == want || tex_need_pfv(actual, want) != 0 {
            return base;
        }
        if off == 0
            && !(*twin).is_null()
            && send!(*twin,c"pixelFormat";usize) == want
            && send!(*twin,c"parentTexture";Id) == base
        {
            return *twin;
        }
        let view = send!(base,c"newTextureViewWithPixelFormat:",usize=>want;Id);
        if view.is_null() {
            return base;
        }
        if off != 0 {
            return objc_autorelease(view);
        }
        own_view_mark_direct(view);
        if !(*twin).is_null() {
            feo_pkg_unref(*twin);
        }
        objc_storeStrong(twin, view);
        objc_release(view);
        view
    }
}

unsafe extern "C" {
    #[link_name = "g_pkg_share"]
    static mut feo_pkg_share: Map;
    #[link_name = "tex_alias_key"]
    fn alias_words(t: *const core::ffi::c_void) -> AliasWords;
    fn pkg_share_key_from(k: *const Alias) -> Alias;
    fn own_ghost_ref_locked(serial: u64) -> Id;
    fn own_pool_finalize_locked(pool: Id, also: Ref) -> u32;
    fn feo_pkg_ghosts(pool: Id, set: Id);
    fn cpu_tex_drop_pool(pool: Ref);
    fn movie_tex_drop_pool(pool: Ref);
    fn gws_drop_pool(pool: Ref);
    fn feo_pkg_wt_drop(pool: Ref);
    fn feo_pkg_ua_drop(pool: Ref);
    fn feo_pkg_finalize(pool: Id);
    fn gws_drop_range(lo: usize, hi: usize);
    fn own_pool_unmap_range_locked(
        pool: Ref,
        lo: i64,
        hi: i64,
        serials: *mut *mut u64,
        n: *mut u32,
    ) -> u32;
    fn treg_drop_serial_views(serials: *const u64, count: u32);
}

// The hash map owns each weak wrapper, never the package. Acquire a +1
// from the weak runtime before consulting retirement under the serial lock.
unsafe fn load_package(raw: Id, skip_retired: bool) -> Id {
    unsafe {
        let obj = objc_loadWeakRetained(NvPkgRef { raw }.pkg());
        if skip_retired && !obj.is_null() && *(NvPkg { raw: obj }).retired() != 0 {
            objc_release(obj);
            NIL
        } else {
            obj
        }
    }
}

#[cold]
fn exhausted(compacting: bool) -> ! {
    unsafe {
        if compacting {
            log!("FATAL packaged-texture sharing table compaction");
        } else {
            log!("FATAL packaged-texture sharing table");
        }
    }
    std::process::abort()
}

// Eviction is local to a single pool. Compact before growing the table, so
// a permanent pool can cycle through unbounded numbers of short-lived IDs.
unsafe fn compact(map: *mut Map) {
    unsafe {
        let old = ptr::read(map);
        let mut live = 0u64;
        for i in 0..old.cap as usize {
            let slot = old.vals.add(i);
            if (*slot).is_null() {
                continue;
            }
            let pkg = Owned(load_package(*slot, false));
            if pkg.0.is_null() {
                objc_release(*slot);
                *slot = NIL;
            } else {
                live += 1;
            }
        }
        let capacity = ((live + 1) * 2).next_power_of_two().clamp(64, 1 << 30) as usize;
        let keys: *mut u8 = malloc(capacity * old.klen as usize).cast();
        let vals: *mut Id = calloc(capacity, size_of::<Id>()).cast();
        if keys.is_null() || vals.is_null() {
            exhausted(true);
        }
        map.write(Map {
            keys,
            vals,
            klen: old.klen,
            cap: capacity as u32,
            n: 0,
        });
        for i in 0..old.cap as usize {
            let value = *old.vals.add(i);
            if !value.is_null() {
                nvn_hm_put(map, old.keys.add(i * old.klen as usize), value);
            }
        }
        free(old.keys.cast());
        free(old.vals.cast());
    }
}

unsafe fn pool_map(t: &Texture) -> *mut Map {
    unsafe { nvn_hm_get(&raw const feo_pkg_share, ptr::from_ref(&t.pool).cast()).cast() }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn pkg_shared_locked(t: &Texture, key: &Alias) -> Id {
    unsafe {
        let map = pool_map(t);
        if map.is_null() {
            return NIL;
        }
        let normalized = pkg_share_key_from(key);
        let key = ptr::from_ref(&normalized).cast();
        let weak = nvn_hm_get(map, key);
        if weak.is_null() {
            return NIL;
        }
        let pkg = load_package(weak, true);
        if pkg.is_null() {
            objc_release(nvn_hm_del(map, key));
        }
        pkg
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn pkg_shared(t: &Texture) -> Id {
    unsafe {
        let key = tex_alias_key(ptr::from_ref(t).cast());
        with_owner(|| pkg_shared_locked(t, &key))
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn pkg_share_put(t: &Texture, pkg: Id) {
    unsafe {
        let k = pkg_share_key_from(&tex_alias_key(ptr::from_ref(t).cast()));
        let weak = send!(NvPkgRef::class(),c"new";Id);
        objc_storeWeak(NvPkgRef { raw: weak }.pkg(), pkg);
        with_owner(|| {
            let mut map = pool_map(t);
            if map.is_null() {
                map = calloc(1, size_of::<Map>()).cast();
                if map.is_null() {
                    exhausted(false);
                }
                (*map).klen = size_of::<Alias>() as u32;
                nvn_hm_put(
                    &raw mut feo_pkg_share,
                    ptr::from_ref(&t.pool).cast(),
                    map.cast(),
                );
            } else if (*map).cap != 0 && ((*map).n + 1) * 4 > (*map).cap * 3 {
                compact(map);
            }
            // Transfer the new weak wrapper's +1 into the table and drop
            // the replaced wrapper while the owner lock is still held.
            objc_release(nvn_hm_put(map, ptr::from_ref(&k).cast(), weak));
        });
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_alias_drop_pool(pool: Id) {
    if pool.is_null() {
        return;
    }
    unsafe {
        feo_pkg_finalize(pool);
        cpu_tex_drop_pool(pool);
        movie_tex_drop_pool(pool);
        feo_pkg_wt_drop(pool);
        gws_drop_pool(pool);
        feo_pkg_ua_drop(pool);
    }
}

// treg_finalize_pool already holds the registry lock. Hold both locks until
// the serial owner has retired all remaining packages, including ghosts.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_pkg_finalize_locked(pool: Id, gone: *const u64, n: usize) {
    let _pool = Autopool::push();
    unsafe {
        with_owner(|| {
            feo_tile_image_drop(&raw const g_images, pool);
            let set = send!(objc_getClass(c"NSMutableSet".as_ptr()),c"set";Id);
            let map = nvn_hm_del(&raw mut feo_pkg_share, ptr::from_ref(&pool).cast()).cast::<Map>();
            if !map.is_null() {
                for i in 0..(*map).cap as usize {
                    let weak = *(*map).vals.add(i);
                    if weak.is_null() {
                        continue;
                    }
                    let pkg = Owned(load_package(weak, false));
                    if !pkg.0.is_null() {
                        send!(set,c"addObject:",Id=>pkg.0;());
                    }
                    objc_release(weak);
                }
                free((*map).keys.cast());
                free((*map).vals.cast());
                free(map.cast());
            }
            for i in 0..n {
                let ghost = own_ghost_ref_locked(*gone.add(i));
                if !ghost.is_null() {
                    send!(set,c"addObject:",Id=>ghost;());
                }
            }
            feo_pkg_ghosts(pool, set);
            own_pool_finalize_locked(pool, set);
        });
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_alias_drop_range(pool: Ref, base: Ref, off: u64, len: u64) {
    if pool.is_null() || len == 0 || off > i64::MAX as u64 || len > i64::MAX as u64 - off {
        return;
    }
    unsafe {
        if !base.is_null() {
            let lo = (base as usize).wrapping_add(off as usize);
            if let Some(hi) = lo.checked_add(len as usize) {
                gws_drop_range(lo, hi);
            }
        }
        let mut serials = null_mut();
        let mut n = 0;
        with_owner(|| {
            own_pool_unmap_range_locked(pool, off as i64, (off + len) as i64, &mut serials, &mut n)
        });
        if n != 0 {
            treg_drop_serial_views(serials, n);
            free(serials.cast());
        }
    }
}

unsafe extern "C" {
    fn clock_gettime_nsec_np(clock: u32) -> u64;
    fn feo_pkg_release(obj: Id);
    static mut g_spare_pkgs: Id;
    static g_spare_last: AtomicU64;
    static g_spare_trimmed: AtomicU64;
    static g_spare_trimmed_bytes: AtomicU64;
    static g_spare_held: AtomicU64;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn spare_note(raw: Id) {
    unsafe {
        if g_spare_pkgs.is_null() {
            let table = send!(objc_getClass(c"NSHashTable".as_ptr()),c"weakObjectsHashTable";Id);
            objc_storeStrong(&raw mut g_spare_pkgs, table);
        }
        *NvPkg { raw }.spare_t() = clock_gettime_nsec_np(6);
        send!(g_spare_pkgs,c"addObject:",Id=>raw;());
    }
}

// Submit-thread only. Keep the weak NSHashTable, but collect retired entries
// during the walk and only mutate the table after its enumeration finishes.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_pkg_trim(table: Id, idle: u64, all: i32, out: *mut u32) -> u64 {
    let _pool = Autopool::push();
    unsafe {
        let now = clock_gettime_nsec_np(6);
        if !out.is_null() {
            *out = 0;
        }
        if send!(table,c"count";usize) == 0
            || (all == 0 && now.wrapping_sub(g_spare_last.load(Relaxed)) < 250_000_000)
        {
            return 0;
        }
        g_spare_last.store(now, Relaxed);
        let mut n = 0u32;
        let mut bytes = 0u64;
        let mut held = 0u64;
        let mut gone = NIL;
        let entries = send!(table,c"objectEnumerator";Id);
        loop {
            let pkg = send!(entries,c"nextObject";Id);
            if pkg.is_null() {
                break;
            }
            let pkg = NvPkg { raw: pkg };
            let slot = pkg.spare();
            let stamp = *pkg.spare_t();
            let spare = *slot;
            if !spare.is_null() {
                if all == 0 && now.wrapping_sub(stamp) < idle {
                    held += 1;
                    continue;
                }
                n += 1;
                if send!(spare,c"heap";Id).is_null() {
                    bytes += send!(spare,c"allocatedSize";usize) as u64;
                }
                feo_pkg_release(spare);
                objc_storeStrong(slot, NIL);
            }
            if gone.is_null() {
                gone = send!(objc_getClass(c"NSMutableArray".as_ptr()),c"array";Id);
            }
            send!(gone,c"addObject:",Id=>pkg.raw;());
        }
        let retired = send!(gone,c"objectEnumerator";Id);
        loop {
            let pkg = send!(retired,c"nextObject";Id);
            if pkg.is_null() {
                break;
            }
            send!(table,c"removeObject:",Id=>pkg;());
        }
        g_spare_trimmed.fetch_add(n as u64, SeqCst);
        g_spare_trimmed_bytes.fetch_add(bytes, SeqCst);
        g_spare_held.store(held, SeqCst);
        if !out.is_null() {
            *out = n;
        }
        bytes
    }
}

unsafe extern "C" {
    fn getpagesize() -> i32;
    fn nvn_dirty_span(addr: usize, len: usize) -> Ref;
    fn nvn_dirty_describe(addr: usize, span: Ref, out: *mut c_char, n: usize);
    fn nvn_dirty_since_span(span: Ref, addr: usize, len: usize, stamp: u64) -> i32;
    fn nvn_dirty_now() -> u64;
    fn nvn_dirty_protect(addr: usize, len: usize);
    fn memcmp(a: Ref, b: Ref, len: usize) -> i32;
}

fn page_size() -> usize {
    static SIZE: OnceLock<usize> = OnceLock::new();
    *SIZE.get_or_init(|| unsafe { getpagesize() as usize })
}

#[unsafe(no_mangle)]
extern "C" fn dirtycheck() -> i32 {
    static ON: OnceLock<bool> = OnceLock::new();
    i32::from(*ON.get_or_init(|| unsafe {
        let env = getenv(c"DM_NVN_DIRTYCHECK".as_ptr());
        !env.is_null() && !matches!(CStr::from_ptr(env).to_bytes(), b"" | b"0" | b"off")
    }))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn full_hash(mem: *const u8, n: usize) -> u64 {
    let mut h = 1_469_598_103_934_665_603u64;
    for i in 0..n {
        h = (h ^ u64::from(unsafe { *mem.add(i) })).wrapping_mul(1_099_511_628_211);
    }
    h
}

struct Audit {
    hash: *mut u64,
    pages: *mut *mut u64,
    count: *mut u32,
    missed: *mut u32,
    frame: *mut u64,
    submission: *mut u64,
    span: Ref,
    stamp: u64,
    stored: u32,
}

impl NvPkg {
    unsafe fn audit(self) -> Audit {
        unsafe {
            Audit {
                hash: self.hash(),
                pages: self.ph(),
                count: self.nph(),
                missed: self.missed(),
                frame: self.up_frame(),
                submission: self.up_sub(),
                span: *self.span(),
                stamp: *self.stamp(),
                stored: *self.stored(),
            }
        }
    }
}

struct Pages {
    start: usize,
    end: usize,
    base: usize,
    page: usize,
}
impl Pages {
    fn of(t: &Texture) -> Self {
        let page = page_size();
        let start = t.mem as usize;
        Self {
            start,
            end: start.wrapping_add(t.layout.size as usize),
            base: start & !(page - 1),
            page,
        }
    }
    fn count(&self) -> u32 {
        self.end.wrapping_sub(self.base).div_ceil(self.page) as u32
    }
    fn page(&self, i: u32) -> (usize, usize, usize) {
        let addr = self.base + i as usize * self.page;
        (addr, addr.max(self.start), (addr + self.page).min(self.end))
    }
    unsafe fn hash(&self, i: u32) -> u64 {
        let (_, lo, hi) = self.page(i);
        unsafe { full_hash(lo as *const u8, hi - lo) }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn pkg_hash_take(raw: Id, t: &Texture) {
    if dirtycheck() == 0 {
        return;
    }
    unsafe {
        let pkg = NvPkg { raw };
        if *pkg.sparse() != 0 {
            return;
        }
        let a = pkg.audit();
        *a.hash = full_hash(t.mem, t.layout.size as usize);
        let pages = Pages::of(t);
        let count = pages.count();
        if count != *a.count {
            free((*a.pages).cast());
            *a.pages = malloc(count as usize * size_of::<u64>()).cast();
            *a.count = if (*a.pages).is_null() { 0 } else { count };
        }
        for i in 0..*a.count {
            *(*a.pages).add(i as usize) = pages.hash(i);
        }
        *a.frame = own_hook_frame();
        *a.submission = feo_pkg_submission();
        *a.missed = 0;
    }
}

// A first pass records totals, a second pass prints up to six page details.
// Keep that order: these are diagnostics for live, possibly changing storage.
#[unsafe(no_mangle)]
unsafe extern "C" fn pkg_miss_report(raw: Id, t: &Texture, now: u64) {
    static REPORTS: AtomicI32 = AtomicI32::new(0);
    unsafe {
        let a = NvPkg { raw }.audit();
        if *a.missed != 0 || REPORTS.load(Relaxed) >= 16 {
            return;
        }
        *a.missed = 1;
        REPORTS.fetch_add(1, Relaxed);
        let pages = Pages::of(t);
        let mut changed = 0u32;
        let mut first = -1;
        let mut last = -1;
        for i in 0..*a.count {
            if pages.hash(i) != *(*a.pages).add(i as usize) {
                if changed == 0 {
                    first = i as i32;
                }
                last = i as i32;
                changed += 1;
            }
        }
        let span = nvn_dirty_span(pages.start, t.layout.size as usize);
        log!(
            "[RED] dirty-page miss: texture ser=%llu %ux%ux%u format %#x target %d levels %u, %llu bytes at %p: its content changed with no write seen; %u of its %u host pages changed (pages %d-%d), uploaded at frame %llu submission %llu (now %llu, %llu), stamp %llu, clock %llu, GPU stores into it %u, kept range %p, range now %p",
            t.serial,
            t.d.width,
            t.d.height,
            t.d.depth,
            t.d.format,
            t.d.target,
            t.d.levels,
            t.layout.size,
            t.mem,
            changed,
            *a.count,
            first,
            last,
            *a.frame,
            *a.submission,
            own_hook_frame(),
            feo_pkg_submission(),
            a.stamp,
            now,
            a.stored,
            a.span,
            span
        );
        let mut shown = 0;
        for i in 0..*a.count {
            if shown == 6 {
                break;
            }
            if pages.hash(i) == *(*a.pages).add(i as usize) {
                continue;
            }
            shown += 1;
            let (addr, lo, hi) = pages.page(i);
            let offset = (lo - pages.start) as u64;
            let layer = offset.checked_div(t.layout.layer_size).unwrap_or(0) as u32;
            let local = offset.checked_rem(t.layout.layer_size).unwrap_or(offset);
            let mut level = 0;
            while level + 1 < t.d.levels && nvn_tex_level_offset(&t.d, level + 1) <= local {
                level += 1;
            }
            let mut buf = [0; 512];
            nvn_dirty_describe(lo, a.span, buf.as_mut_ptr(), buf.len());
            log!(
                "[RED] dirty-page miss ser=%llu page %u (%p, its bytes %#llx-%#llx, layer %u level %u): %s",
                t.serial,
                i,
                addr as Ref,
                offset,
                hi - pages.start,
                layer,
                level,
                buf.as_ptr()
            );
        }
    }
}

// The pool is 4 KiB aligned but macOS usually tracks writes per 16 KiB page.
// Snapshot only bytes of the first and last partial pages. With no full
// interior page, retain a single contiguous snapshot of the whole texture.
#[derive(Debug, PartialEq, Eq)]
struct Boundaries {
    start: [usize; 2],
    len: [usize; 2],
    interior: usize,
    interior_bytes: usize,
}
impl Boundaries {
    fn new(addr: usize, len: usize, page: usize) -> Self {
        let end = addr.wrapping_add(len);
        let lo = addr.wrapping_add(page - 1) & !(page - 1);
        let hi = end & !(page - 1);
        if hi <= lo {
            Self {
                start: [addr, 0],
                len: [len, 0],
                interior: 0,
                interior_bytes: 0,
            }
        } else {
            Self {
                start: [addr, hi],
                len: [lo - addr, end - hi],
                interior: lo,
                interior_bytes: hi - lo,
            }
        }
    }
    fn of(t: &Texture) -> Self {
        Self::new(t.mem as usize, t.layout.size as usize, page_size())
    }
    unsafe fn dirty(&self, span: Ref, stamp: u64) -> bool {
        self.interior_bytes > 0
            && unsafe { nvn_dirty_since_span(span, self.interior, self.interior_bytes, stamp) != 0 }
    }
}

unsafe extern "C" {
    static g_pkg_edge_allocs: AtomicU64;
    static g_pkg_edge_bytes: AtomicU64;
    static g_pkg_edge_peak_bytes: AtomicU64;
    static g_pkg_edge_fails: AtomicU64;
    static g_pkg_edge_fail_bytes: AtomicU64;
    static mut g_pkg_edge_skips: u64;
    fn feo_pkg_pending(t: *const Texture, lo: usize, hi: usize) -> i32;
}

impl NvPkg {
    unsafe fn snapshot(self) -> Snapshot {
        unsafe {
            Snapshot {
                span: *self.span(),
                stamp: self.stamp(),
                edges: self.edge(),
                sizes: self.edge_n(),
                buffer: self.eb(),
                sparse: *self.sparse(),
            }
        }
    }
}

struct Snapshot {
    span: Ref,
    stamp: *mut u64,
    edges: *mut [*mut u8; 2],
    sizes: *mut [u32; 2],
    buffer: *mut Id,
    sparse: i32,
}
impl Snapshot {
    unsafe fn release_edge(&self, i: usize) {
        unsafe {
            let data = (*self.edges)[i];
            if !data.is_null() && (*self.buffer).is_null() {
                g_pkg_edge_allocs.fetch_sub(1, Relaxed);
                g_pkg_edge_bytes.fetch_sub((*self.sizes)[i] as u64, Relaxed);
                free(data.cast());
            }
        }
    }
    unsafe fn clear(&self) {
        unsafe {
            for i in 0..2 {
                self.release_edge(i);
            }
            *self.edges = [null_mut(); 2];
            *self.sizes = [0; 2];
        }
    }
    fn tracks(&self, t: &Texture) -> bool {
        self.sparse == 0 && !self.span.is_null() && !t.mem.is_null()
    }
}
fn allocated(bytes: usize) {
    unsafe {
        g_pkg_edge_allocs.fetch_add(1, Relaxed);
        let now = g_pkg_edge_bytes.fetch_add(bytes as u64, Relaxed) + bytes as u64;
        if now > g_pkg_edge_peak_bytes.load(Relaxed) {
            g_pkg_edge_peak_bytes.fetch_max(now, Relaxed);
        }
    }
}
fn failed(bytes: usize) {
    unsafe {
        g_pkg_edge_fails.fetch_add(1, Relaxed);
        g_pkg_edge_fail_bytes.fetch_add(bytes as u64, Relaxed);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn pkg_edges_drop(raw: Id) {
    unsafe {
        NvPkg { raw }.snapshot().clear();
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn pkg_edges_take(raw: Id, t: &Texture) {
    unsafe {
        let s = NvPkg { raw }.snapshot();
        s.clear();
        if !s.tracks(t) {
            return;
        }
        let range = Boundaries::of(t);
        let total = range.len[0] + range.len[1];
        let buffer = *s.buffer;
        let mut mapped: *mut u8 = null_mut();
        if !buffer.is_null() {
            mapped = send!(buffer,c"contents";*mut u8);
            let len = send!(buffer,c"length";usize);
            if mapped.is_null() || len < total {
                failed(total);
                warn!(
                    178,
                    "packaged-texture edge snapshot skipped (shared buffer %p len %lu < %zu, ser=%llu %ux%u format %#x): falling back to conservative re-upload",
                    mapped,
                    len,
                    total,
                    t.serial,
                    t.d.width,
                    t.d.height,
                    t.d.format
                );
                return;
            }
        }
        for (i, bytes) in range.len.into_iter().enumerate() {
            if bytes == 0 {
                continue;
            }
            let dst = if mapped.is_null() {
                let mem = malloc(bytes).cast::<u8>();
                if mem.is_null() {
                    failed(bytes);
                    warn!(
                        178,
                        "packaged-texture edge snapshot allocation failed (%zu bytes, edge %d of ser=%llu %ux%u format %#x, live edge snapshots %llu / %llu KB): falling back to conservative re-upload",
                        bytes,
                        i as i32,
                        t.serial,
                        t.d.width,
                        t.d.height,
                        t.d.format,
                        g_pkg_edge_allocs.load(Relaxed),
                        g_pkg_edge_bytes.load(Relaxed) >> 10
                    );
                    s.clear();
                    return;
                }
                allocated(bytes);
                mem
            } else {
                mapped.add(i * range.len[0])
            };
            (*s.edges)[i] = dst;
            (*s.sizes)[i] = bytes as u32;
            ptr::copy_nonoverlapping(range.start[i] as *const u8, dst, bytes);
        }
        // A write between upload and snapshot could contaminate just the
        // snapshot. Invalidate both edges if the original stamp is stale.
        if nvn_dirty_since_span(s.span, t.mem as usize, t.layout.size as usize, *s.stamp) != 0 {
            s.clear();
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn pkg_edges_gpu(
    raw: Id,
    t: &Texture,
    first: &mut u64,
    offset: &mut u64,
    last: &mut u64,
) -> Id {
    *first = 0;
    *offset = u64::MAX;
    *last = 0;
    if raw.is_null() {
        return NIL;
    }
    let s = unsafe { NvPkg { raw }.snapshot() };
    if !s.tracks(t) {
        return NIL;
    };
    let range = Boundaries::of(t);
    let [a, b] = range.len;
    let total = a + b;
    if total == 0 {
        return NIL;
    }
    unsafe {
        if (*s.buffer).is_null() {
            let buffer = Owned(
                send!(feo_pkg_device(),c"newBufferWithLength:options:",usize=>total,usize=>0;Id),
            );
            let dst = send!(buffer.0,c"contents";*mut u8);
            if dst.is_null() || send!(buffer.0,c"length";usize) < total {
                // A failed promotion must also evict the heap copy. The GPU
                // will still update the original storage behind our back.
                failed(total);
                warn!(
                    178,
                    "packaged-texture edge snapshot buffer unavailable (%llu bytes, ser=%llu %ux%u format %#x): falling back to conservative re-upload",
                    total,
                    t.serial,
                    t.d.width,
                    t.d.height,
                    t.d.format
                );
                s.clear();
                return NIL;
            }
            feo_pkg_resident(buffer.0);
            for i in 0..2 {
                let bytes = (*s.sizes)[i] as usize;
                if bytes != 0 {
                    let mapped = dst.add(i * a);
                    ptr::copy_nonoverlapping((*s.edges)[i], mapped, bytes);
                    s.release_edge(i);
                    (*s.edges)[i] = mapped;
                }
            }
            objc_storeStrong(s.buffer, buffer.0);
        }
        *first = a as u64;
        if b != 0 {
            *offset = (range.start[1] - range.start[0]) as u64;
            *last = b as u64;
        }
        *s.buffer
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn pkg_inner_written(raw: Id, t: &Texture) -> i32 {
    unsafe {
        let p = NvPkg { raw };
        i32::from(Boundaries::of(t).dirty(*p.span(), *p.stamp()))
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn pkg_edges_clean(raw: Id, t: &Texture) -> i32 {
    unsafe {
        let s = NvPkg { raw }.snapshot();
        if s.span.is_null() || *s.sizes == [0; 2] {
            return 0;
        }
        let addr = t.mem as usize;
        let len = t.layout.size as usize;
        // A queued GPU write can race the comparison. Advancing the stamp
        // before that write would permanently lose the updated pixels.
        if feo_pkg_pending(t, addr, addr.wrapping_add(len)) != 0 {
            return 0;
        }
        let range = Boundaries::of(t);
        let now = nvn_dirty_now();
        nvn_dirty_protect(addr, len);
        if range.dirty(s.span, *s.stamp) {
            return 0;
        }
        for (i, address) in range.start.into_iter().enumerate() {
            let size = (*s.sizes)[i] as usize;
            if size != 0 && memcmp((*s.edges)[i].cast(), address as Ref, size) != 0 {
                return 0;
            }
        }
        *s.stamp = now;
        g_pkg_edge_skips = g_pkg_edge_skips.wrapping_add(1);
        1
    }
}

// ShaderWrite disables some lossless Apple GPU compression paths. Bindless
// image registration latches the first writable class, not every NVN2 image.
unsafe extern "C" {
    static g_nvn2_sw_latched_mask: AtomicU64;
    static g_nvn2_sw_unlatched_made: AtomicI32;
    fn dm_sdk_ounce() -> i32;
    fn feo_pkg_writable(pf: usize, target: i32) -> i32;
}

#[unsafe(no_mangle)]
extern "C" fn pf_r32i(pf: usize) -> i32 {
    i32::from(matches!(pf, 53 | 54))
}

#[unsafe(no_mangle)]
extern "C" fn dev_atomic64() -> i32 {
    // Before the first device is published, a negative result is provisional.
    static HAVE: AtomicI32 = AtomicI32::new(-1);
    let cached = HAVE.load(Relaxed);
    if cached >= 0 {
        return cached;
    }
    unsafe {
        let dev = feo_pkg_device();
        if dev.is_null() {
            return 0;
        }
        let supports = i32::from(send!(dev,c"supportsFamily:",usize=>1009;bool));
        HAVE.store(supports, Relaxed);
        supports
    }
}

#[unsafe(no_mangle)]
extern "C" fn pf_atomic(pf: usize) -> i32 {
    i32::from(pf_r32i(pf) != 0 || pf == 103 && dev_atomic64() != 0)
}

#[unsafe(no_mangle)]
extern "C" fn lazy_sw_on() -> i32 {
    static ON: OnceLock<bool> = OnceLock::new();
    i32::from(*ON.get_or_init(||unsafe{
        let env=getenv(c"DM_NVN_LAZY_SW".as_ptr());
        let enabled=env.is_null()||atoi(env)!=0;
        if !enabled{log!("DM_NVN_LAZY_SW=0: non-IMAGE NVN2 textures receive MTLTextureUsageShaderWrite at creation");}
        enabled
    }))
}

#[unsafe(no_mangle)]
extern "C" fn nvn2_sw_class_bit(kind: i32, class: i32, atom: i32) -> i32 {
    if (0..10).contains(&kind) && (0..3).contains(&class) {
        (kind * 3 + class) * 2 + i32::from(atom != 0)
    } else {
        -1
    }
}

fn shader_class(pf: usize) -> u32 {
    match pf as i32 {
        13 | 23 | 33 | 53 | 63 | 73 | 91 | 103 | 113 | 123 => 1,
        14 | 24 | 34 | 54 | 64 | 74 | 104 | 114 | 124 => 2,
        _ => 0,
    }
}

// Encode a whole compatible family in one mask. Six bits per Metal type,
// with float accepting formatted writes of any class, and an extra bit
// for atomic access. 2D, 2D array, cube and cube array can view one another.
fn shader_mask(target: i32, pf: usize, atomic: bool) -> u64 {
    let class = shader_class(pf);
    let mut bits = if pf == 93 {
        0b01_01_01u64
    } else {
        1 | (1 << (2 * class))
    };
    if atomic {
        bits |= 2 << (2 * class);
    }
    match target {
        2 => bits << (6 * 7),
        5 => bits << (6 * 4),
        6 => bits << (6 * 8),
        BUFFER => bits << (6 * 9),
        _ => bits * ((1 << (6 * 2)) | (1 << (6 * 3)) | (1 << (6 * 5)) | (1 << (6 * 6))),
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn img_usage(t: &Texture, pf: usize) -> usize {
    let d = &t.d;
    unsafe {
        if d.flags & IMAGE == 0 {
            if dm_sdk_ounce() == 0
                || d.samples > 1
                || d.flags & 2 != 0
                || matches!(d.format,0x31..=0x36|0x41..=0x50|0x79..=0x94)
                || feo_pkg_writable(pf, d.target) == 0
            {
                return 0;
            }
            if lazy_sw_on() != 0 && d.target != BUFFER && d.flags & SPARSE == 0 {
                let latched = g_nvn2_sw_latched_mask.load(Acquire);
                if latched == 0 || latched & shader_mask(d.target, pf, pf_atomic(pf) != 0) == 0 {
                    if g_nvn2_sw_unlatched_made.load(Relaxed) == 0 {
                        g_nvn2_sw_unlatched_made.store(1, Release);
                    }
                    return 0;
                }
            }
        }
        WRITE | if pf_atomic(pf) != 0 { ATOMIC } else { 0 }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn tex_atomic_capable(base: Id) -> i32 {
    // Metal omits ShaderAtomic when reporting usage. All writable R32
    // textures (and RG32Uint on Apple9 and newer) were created with it.
    unsafe {
        i32::from(
            pf_atomic(send!(base,c"pixelFormat";usize)) != 0
                && send!(base,c"usage";usize) & WRITE != 0,
        )
    }
}

fn can_reinterpret(pf: usize) -> bool {
    matches!(pf,55|60|62..=65|70..=74|80|81|90..=93)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn tex_atomic_alias(base: Id) -> i32 {
    unsafe {
        i32::from(
            can_reinterpret(send!(base,c"pixelFormat";usize))
                && matches!(send!(base,c"textureType";usize), 2 | 3)
                && send!(base,c"sampleCount";usize) == 1
                && send!(base,c"storageMode";usize) == PRIVATE
                && send!(base,c"buffer";Id).is_null()
                && !send!(base,c"isSparse";bool),
        )
    }
}

// Capture the pool flags and byte count while the pool is still live. Later
// memory census walks only this value object attached to the base texture.
#[unsafe(no_mangle)]
unsafe extern "C" fn tex_meta_set(texture: Id, t: Option<&Texture>, kind: u32, sparse_gpu: i32) {
    let Some(t) = t else {
        return;
    };
    if texture.is_null() {
        return;
    }
    unsafe {
        let parent = send!(texture,c"parentTexture";Id);
        let base = if parent.is_null() { texture } else { parent };
        let object = Owned(send!(NvTexMeta::class(),c"new";Id));
        let meta = NvTexMeta { raw: object.0 };
        *meta.mem() = t.mem as usize;
        *meta.guest_bytes() = t.layout.size;
        *meta.pool_flags() = if t.pool.is_null() { 0 } else { (*t.pool).flags };
        *meta.nvn_format() = t.d.format as u32;
        *meta.kind() = kind as u8;
        *meta.has_layout() = t.has_layout;
        *meta.sparse_pool() = u8::from(!t.pool.is_null() && nvn_sparse_pool(t.pool.cast()) != 0);
        *meta.sparse_gpu() = u8::from(sparse_gpu != 0);
        objc_setAssociatedObject(base, (&raw const g_tex_meta_key).cast(), object.0, 1);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn tex_2d_size_exceeds_limit(t: &Texture) -> i32 {
    let size = t.d.width.max(t.d.height);
    i32::from(
        size > 16384
            && (size > 32768
                || t.d.target != 1
                || !unsafe { send!(feo_pkg_device(),c"supportsFamily:",usize=>1010;bool) }),
    )
}

fn supported_samples(mut count: u32, accepts: impl Fn(u32) -> bool) -> u32 {
    while count > 2 && !accepts(count) {
        count >>= 1;
    }
    count
}

#[unsafe(no_mangle)]
extern "C" fn gpu_samples(count: u32) -> u32 {
    static HAVE: [AtomicU8; 17] = [const { AtomicU8::new(0) }; 17];
    if !(3..=16).contains(&count) {
        return count;
    }
    unsafe {
        let device = feo_pkg_device();
        if device.is_null() {
            return count;
        }
        let entry = &HAVE[count as usize];
        let cached = entry.load(Relaxed);
        if cached != 0 {
            return cached as u32;
        }
        let sample = supported_samples(
            count,
            |n| send!(device,c"supportsTextureSampleCount:",usize=>n as usize;bool),
        );
        entry.store(sample as u8, Relaxed);
        sample
    }
}

#[repr(C)]
#[derive(Default)]
struct Descriptor {
    kind: u32,
    width: u32,
    height: u32,
    depth: u32,
    layers: u32,
    levels: u32,
    samples: u32,
}
unsafe extern "C" {
    static g_pfv: [u32; 33];
    fn feo_tile_desc(d: &TexDesc, out: &mut Descriptor) -> i32;
    fn feo_tile_usage(
        table: *const [u32; 33],
        kind: usize,
        pf: usize,
        format: i32,
        packaged: i32,
        extra: usize,
    ) -> usize;
}

fn into_object(obj: Owned) -> Id {
    let id = obj.0;
    core::mem::forget(obj);
    id
}
fn descriptor() -> Owned {
    unsafe { Owned(send!(objc_getClass(c"MTLTextureDescriptor".as_ptr()),c"new";Id)) }
}

// Returns +1 for the driver's ns_returns_retained declaration. Reject illegal
// shapes before setting up a descriptor that Metal validation would abort on.
#[unsafe(no_mangle)]
unsafe extern "C" fn tex_desc(t: &Texture, packaged: i32) -> Id {
    static DOWNGRADED: AtomicBool = AtomicBool::new(false);
    let d = &t.d;
    let mut pf = 0;
    unsafe {
        if nvn_fmt_to_mtl(d.format, &mut pf, null_mut()) == 0 || pf == 0 {
            warn!(
                0,
                "texture format %#x has no Metal equivalent (first case)", d.format
            );
            return NIL;
        }
        if tex_2d_size_exceeds_limit(t) != 0 || d.depth > 2048 {
            warn!(
                71,
                "texture size exceeds Metal limits: %u×%u×%u levels %u format %#x target %d (first case ser=%llu)",
                d.width,
                d.height,
                d.depth,
                d.levels,
                d.format,
                d.target,
                t.serial
            );
            return NIL;
        }
        let mut plan = Descriptor::default();
        match feo_tile_desc(d, &mut plan) {
            1 => {
                warn!(1, "buffer textures (TARGET_BUFFER) not implemented");
                return NIL;
            }
            113 => {
                warn!(
                    113,
                    "texture of %lu layers exceeds Metal's 2048: not made (format %#x target %d, first case ser=%llu)",
                    plan.layers as usize,
                    d.format,
                    d.target,
                    t.serial
                );
                return NIL;
            }
            114 => {
                warn!(
                    114,
                    "texture %u×%u×%u declares %lu levels, its size holds %lu: made with %lu, the others are not kept (format %#x, first case ser=%llu)",
                    d.width,
                    d.height,
                    d.depth,
                    d.levels as usize,
                    plan.levels as usize,
                    plan.levels as usize,
                    d.format,
                    t.serial
                );
            }
            _ => {}
        }
        let obj = descriptor();
        send!(obj.0,c"setPixelFormat:",usize=>pf as usize;());
        send!(obj.0,c"setTextureType:",usize=>plan.kind as usize;());
        send!(obj.0,c"setWidth:",usize=>plan.width as usize;());
        send!(obj.0,c"setHeight:",usize=>plan.height as usize;());
        send!(obj.0,c"setDepth:",usize=>plan.depth as usize;());
        send!(obj.0,c"setArrayLength:",usize=>plan.layers as usize;());
        send!(obj.0,c"setMipmapLevelCount:",usize=>plan.levels as usize;());
        if matches!(plan.kind, 4 | 8) {
            let mut samples = plan.samples;
            let have = gpu_samples(samples);
            if have >= 2 && have != samples {
                if !DOWNGRADED.swap(true, SeqCst) {
                    log!(
                        "multisample texture of %lu samples: made with %u, the most this GPU has (format %#x, first case ser=%llu)",
                        samples as usize,
                        have,
                        d.format,
                        t.serial
                    );
                }
                samples = have;
            }
            if samples < 2
                || !send!(feo_pkg_device(),c"supportsTextureSampleCount:",usize=>samples as usize;bool)
            {
                warn!(
                    115,
                    "multisample texture of %lu samples: this GPU has no such texture, not made (format %#x, first case ser=%llu)",
                    samples as usize,
                    d.format,
                    t.serial
                );
                return NIL;
            }
            send!(obj.0,c"setSampleCount:",usize=>samples as usize;());
        }
        let pf = pf as usize;
        let usage = feo_tile_usage(
            &raw const g_pfv,
            plan.kind as usize,
            pf,
            d.format,
            packaged,
            img_usage(t, pf),
        );
        send!(obj.0,c"setStorageMode:",usize=>PRIVATE;());
        send!(obj.0,c"setUsage:",usize=>usage;());
        into_object(obj)
    }
}

// Texture usage upgrades preserve every serial and view naming the original
// backing. A buffer-backed texture *must* remain a view of that same buffer.
unsafe extern "C" {
    fn own_resolve_ref(serial: u64) -> Id;
    fn own_view_is_direct(obj: Id) -> i32;
    fn own_upgrade(from: Id, to: Id, serial: u64, put: Id) -> i32;
    fn own_epoch();
    fn objc_setAssociatedObject(obj: Id, key: Ref, value: Id, policy: usize);
    fn objc_getAssociatedObject(obj: Id, key: Ref) -> Id;
    static mut g_tex_meta_key: u8;
    fn feo_pkg_hazard(t: *const Texture);
    fn feo_pkg_migrate(t: *const Texture, base: Id, usage: usize) -> Id;
    fn feo_pkg_keep_raw(view: Id, raw: Id);
    fn feo_pkg_take_zero(base: Id) -> i32;
    fn feo_pkg_valid(base: Id) -> i32;
    fn feo_pkg_fill(t: *const Texture, texture: Id, rt: i32);
    fn feo_pkg_blit() -> Id;
    fn feo_pkg_copy(enc: Id, source: Id, destination: Id, slice: usize, level: usize, size: Size);
    fn feo_pkg_note(texture: Id);
    fn feo_pkg_rename(base: Id, texture: Id, package: i32);
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Range {
    start: usize,
    len: usize,
}
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Size {
    width: usize,
    height: usize,
    depth: usize,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct Swizzle([u8; 4]);
const _: () = {
    assert!(size_of::<Range>() == 16 && size_of::<Size>() == 24 && size_of::<Swizzle>() == 4);
    assert!(size_of::<Descriptor>() == 28);
};

fn slices(kind: usize, layers: usize) -> usize {
    match kind {
        7 => 1,
        5 | 6 => layers * 6,
        _ => layers,
    }
}

fn mip_size(kind: usize, base: Size, level: usize) -> Size {
    let mip = |n: usize| n.checked_shr(level as u32).unwrap_or(0).max(1);
    Size {
        width: mip(base.width),
        height: mip(base.height),
        depth: if kind == 7 { mip(base.depth) } else { 1 },
    }
}

unsafe fn renew_view(texture: Id, view: Id, family: bool) -> Owned {
    unsafe {
        let kind = send!(view,c"textureType";usize);
        let levels = Range {
            start: if family {
                send!(view,c"parentRelativeLevel";usize)
            } else {
                0
            },
            len: send!(view,c"mipmapLevelCount";usize),
        };
        let layers = if family {
            Range {
                start: send!(view,c"parentRelativeSlice";usize),
                len: slices(kind, send!(view,c"arrayLength";usize)),
            }
        } else {
            Range {
                start: 0,
                len: send!(texture,c"arrayLength";usize),
            }
        };
        Owned(
            send!(texture,c"newTextureViewWithPixelFormat:textureType:levels:slices:swizzle:",
            usize=>send!(view,c"pixelFormat";usize),usize=>kind,Range=>levels,Range=>layers,
            Swizzle=>send!(view,c"swizzle";Swizzle);Id),
        )
    }
}

unsafe fn resolve(serial: u64) -> Owned {
    if serial == 0 {
        Owned(NIL)
    } else {
        unsafe { Owned(objc_retain(own_resolve_ref(serial))) }
    }
}

unsafe fn migrate(t: &Texture, base: Id, usage: usize, view: Id) -> Owned {
    unsafe {
        let family = Owned(feo_pkg_migrate(t, base, usage));
        if !family.0.is_null() && !view.is_null() {
            let resolved = resolve(t.serial);
            if obj_is_tex(resolved.0) && send!(resolved.0,c"parentTexture";Id) == family.0 {
                return resolved;
            }
            let replacement = renew_view(family.0, view, true);
            if !replacement.0.is_null() {
                return replacement;
            }
        }
        family
    }
}

struct Shape {
    kind: usize,
    pf: usize,
    size: Size,
    layers: usize,
    levels: usize,
}
impl Shape {
    unsafe fn read(base: Id) -> Self {
        unsafe {
            Self {
                kind: send!(base,c"textureType";usize),
                pf: send!(base,c"pixelFormat";usize),
                size: Size {
                    width: send!(base,c"width";usize),
                    height: send!(base,c"height";usize),
                    depth: send!(base,c"depth";usize),
                },
                layers: send!(base,c"arrayLength";usize),
                levels: send!(base,c"mipmapLevelCount";usize),
            }
        }
    }
    unsafe fn descriptor(&self, base: Id, usage: usize, pf: usize) -> Owned {
        unsafe {
            let d = descriptor();
            send!(d.0,c"setTextureType:",usize=>self.kind;());
            send!(d.0,c"setPixelFormat:",usize=>pf;());
            send!(d.0,c"setWidth:",usize=>self.size.width;());
            send!(d.0,c"setHeight:",usize=>self.size.height;());
            send!(d.0,c"setDepth:",usize=>self.size.depth;());
            send!(d.0,c"setArrayLength:",usize=>self.layers;());
            send!(d.0,c"setMipmapLevelCount:",usize=>self.levels;());
            send!(d.0,c"setSampleCount:",usize=>send!(base,c"sampleCount";usize);());
            send!(d.0,c"setStorageMode:",usize=>send!(base,c"storageMode";usize);());
            send!(d.0,c"setCpuCacheMode:",usize=>send!(base,c"cpuCacheMode";usize);());
            send!(d.0,c"setHazardTrackingMode:",usize=>send!(base,c"hazardTrackingMode";usize);());
            send!(d.0,c"setResourceOptions:",usize=>send!(base,c"resourceOptions";usize);());
            send!(d.0,c"setUsage:",usize=>usage;());
            d
        }
    }
    unsafe fn transfer(&self, t: &Texture, base: Id, upgraded: Id) {
        unsafe {
            let zero = feo_pkg_take_zero(base);
            if zero != 0 || feo_pkg_valid(base) == 0 {
                feo_pkg_fill(t, upgraded, zero);
                return;
            }
            let encoder = Owned(feo_pkg_blit());
            let count = slices(self.kind, self.layers);
            for level in 0..self.levels {
                let size = mip_size(self.kind, self.size, level);
                for slice in 0..count {
                    feo_pkg_copy(encoder.0, base, upgraded, slice, level, size);
                }
            }
        }
    }
}

unsafe fn upgrade_storage(
    shape: &Shape,
    base: Id,
    backing: Id,
    usage: usize,
    reinterpret: Option<usize>,
) -> Owned {
    unsafe {
        let d = shape.descriptor(base, usage, reinterpret.unwrap_or(shape.pf));
        let key = (&raw const g_tex_meta_key).cast();
        let meta = Owned(objc_retain(objc_getAssociatedObject(base, key)));
        let texture = if reinterpret.is_none() && !backing.is_null() {
            Owned(
                send!(backing,c"newTextureWithDescriptor:offset:bytesPerRow:",Id=>d.0,
                usize=>send!(base,c"bufferOffset";usize),usize=>send!(base,c"bufferBytesPerRow";usize);Id),
            )
        } else {
            Owned(send!(feo_pkg_device(),c"newTextureWithDescriptor:",Id=>d.0;Id))
        };
        if texture.0.is_null() {
            return texture;
        }
        if reinterpret.is_some() {
            // Reinterpret to R32 storage for atomics, keeping the original
            // format as a sample/render view. The raw owner defers release.
            let view = Owned(send!(texture.0,c"newTextureViewWithPixelFormat:",usize=>shape.pf;Id));
            if !view.0.is_null() {
                feo_pkg_resident(texture.0);
                if !meta.0.is_null() {
                    objc_setAssociatedObject(texture.0, key, meta.0, 1);
                }
                feo_pkg_keep_raw(view.0, texture.0);
            }
            view
        } else {
            if !meta.0.is_null() {
                objc_setAssociatedObject(texture.0, key, meta.0, 1);
            }
            feo_pkg_resident(texture.0);
            texture
        }
    }
}

unsafe fn replace_view(t: &Texture, base: Id, upgraded: Id, view: Id) -> Owned {
    static VIEWS: AtomicI32 = AtomicI32::new(0);
    unsafe {
        let new_view = if !view.is_null() {
            let new_view = renew_view(upgraded, view, false);
            if !new_view.0.is_null() && own_view_is_direct(view) != 0 {
                own_view_mark_direct(new_view.0);
            }
            let index = VIEWS.fetch_add(1, Relaxed);
            if index < 4 {
                log!(
                    "storage-sharing view ser=%llu made again on its upgraded parent (%d so far)",
                    t.serial,
                    index + 1
                );
            }
            if new_view.0.is_null() {
                warn!(
                    151,
                    "cannot make the storage-sharing view ser=%llu again on its upgraded parent: it keeps the old storage",
                    t.serial
                );
            }
            new_view
        } else {
            Owned(NIL)
        };
        let publish = if !view.is_null() {
            new_view.0
        } else if t.serial != 0 {
            upgraded
        } else {
            NIL
        };
        own_upgrade(base, upgraded, t.serial, publish);
        feo_pkg_rename(base, upgraded, 0);
        feo_pkg_release(base);
        new_view
    }
}

unsafe fn replace_package(t: &Texture, holder: Id, upgraded: Id, view: Id) -> Owned {
    unsafe {
        let pkg = NvPkg { raw: holder };
        let old = Owned(objc_retain(*pkg.tex()));
        pkg_replace_texture(holder, upgraded);
        feo_pkg_rename(old.0, upgraded, 1);
        feo_pkg_release(old.0);
        own_epoch();
        if !(*pkg.view()).is_null() {
            feo_pkg_unref(*pkg.view());
            objc_storeStrong(pkg.view(), NIL);
            *pkg.vbase() = 0;
        }
        if view.is_null() {
            Owned(NIL)
        } else {
            Owned(objc_retain(pkg_tex_for_fmt(holder, t.d.format, 0, 1)))
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn tex_upgrade(t: &Texture, asked: Id, add: usize, view_pf: usize) -> Id {
    static COUNT: AtomicU64 = AtomicU64::new(0);
    unsafe {
        feo_pkg_hazard(t);
        let holder = resolve(t.serial);
        let package = is_package(holder.0);
        let twin = Owned(if package {
            objc_retain(*NvPkg { raw: holder.0 }.twin())
        } else {
            NIL
        });
        let view = if package {
            if !twin.0.is_null() && (asked == twin.0 || send!(asked,c"parentTexture";Id) == twin.0)
            {
                twin.0
            } else {
                NIL
            }
        } else if obj_is_tex(holder.0) {
            let parent = send!(holder.0,c"parentTexture";Id);
            if !parent.is_null() && (holder.0 == asked || parent == asked) {
                holder.0
            } else {
                NIL
            }
        } else {
            NIL
        };
        let base = if view.is_null() {
            asked
        } else {
            send!(view,c"parentTexture";Id)
        };
        if send!(base,c"isSparse";bool) {
            warn!(
                149,
                "a placement sparse texture needs usage %#lx it was not made with (ser=%llu format %#x): kept as it is, not remade whole",
                add,
                t.serial,
                t.d.format
            );
            return objc_retain(base);
        }
        let backing = send!(base,c"buffer";Id);
        let alias = add & ATOMIC != 0 && pf_atomic(send!(base,c"pixelFormat";usize)) == 0;
        if alias && (tex_atomic_alias(base) == 0 || pf_r32i(view_pf) == 0 || package) {
            return objc_retain(asked);
        }
        if !alias && backing.is_null() && !package {
            let migrated = migrate(t, base, add, view);
            if !migrated.0.is_null() {
                return into_object(migrated);
            }
        }
        let shape = Shape::read(base);
        let mut usage = send!(base,c"usage";usize) | add;
        if tex_atomic_capable(base) != 0 {
            usage |= ATOMIC;
        }
        if alias {
            usage |= VIEW;
        }
        let upgraded = upgrade_storage(&shape, base, backing, usage, alias.then_some(view_pf));
        if upgraded.0.is_null() {
            warn!(
                45,
                "texture upgrade failed ser=%llu format %lu → %lu usage %#lx",
                t.serial,
                shape.pf,
                view_pf,
                usage
            );
            return objc_retain(base);
        }
        if backing.is_null() {
            shape.transfer(t, base, upgraded.0);
        }
        feo_pkg_note(upgraded.0);
        let replacement = if package {
            replace_package(t, holder.0, upgraded.0, view)
        } else {
            replace_view(t, base, upgraded.0, view)
        };
        let purpose = if add & WRITE != 0 {
            c"image writes"
        } else if add & 4 != 0 {
            c"render-target use"
        } else {
            c"format views"
        };
        log!(
            "texture upgraded to allow %s ser=%llu base format %lu → view format %lu (upgrades=%llu)",
            purpose.as_ptr(),
            t.serial,
            shape.pf,
            view_pf,
            COUNT.fetch_add(1, Relaxed) + 1
        );
        if replacement.0.is_null() {
            into_object(upgraded)
        } else {
            into_object(replacement)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_edges_partition_every_byte() {
        for page in [4096, 16384, 65536] {
            for offset in (0..page).step_by(127) {
                for length in [
                    0,
                    1,
                    page - offset,
                    page - 1,
                    page,
                    page + 1,
                    2 * page - 1,
                    2 * page,
                    8 * page + 31,
                ] {
                    let start = page * 3 + offset;
                    let r = Boundaries::new(start, length, page);
                    assert_eq!(r.len[0] + r.interior_bytes + r.len[1], length);
                    assert_eq!(r.start[0], start);
                    if r.interior_bytes != 0 {
                        assert_eq!(start + r.len[0], r.interior);
                        assert_eq!(r.interior % page, 0);
                        assert_eq!(r.interior_bytes % page, 0);
                        assert_eq!(r.interior + r.interior_bytes, r.start[1]);
                        assert_eq!(r.start[1] + r.len[1], start + length);
                        assert!(r.len[0] < page && r.len[1] < page);
                    } else {
                        assert_eq!(r.len, [length, 0]);
                        assert!(length < 2 * page);
                    }
                }
            }
        }
    }

    #[test]
    fn every_latched_class_matches_its_metal_views() {
        for target in -1..12 {
            for pf in 0..=265 {
                let dtt = match target {
                    2 => 7,
                    3 | 4 => 3,
                    5 => 4,
                    6 => 8,
                    8 => 5,
                    9 => 6,
                    10 => 9,
                    _ => 2,
                };
                let atomic = matches!(pf, 53 | 54 | 103);
                let mask = shader_mask(target, pf, atomic);
                for kind in 0..10 {
                    let compatible = dtt == kind
                        || matches!(dtt, 2 | 3 | 5 | 6) && matches!(kind, 2 | 3 | 5 | 6);
                    for class in 0..3 {
                        for write_atomic in 0..2 {
                            let bit = nvn2_sw_class_bit(kind, class, write_atomic);
                            let same = shader_class(pf) == class as u32;
                            let matches = if write_atomic == 0 {
                                pf == 93 || class == 0 || same
                            } else {
                                atomic && same
                            };
                            assert_eq!(mask >> bit & 1 != 0, compatible && matches);
                        }
                    }
                }
            }
        }
        assert_eq!(nvn2_sw_class_bit(10, 0, 1), -1);
        assert_eq!(nvn2_sw_class_bit(-1, 0, 0), -1);
        assert_eq!(nvn2_sw_class_bit(9, 3, 0), -1);
    }

    #[test]
    fn copy_plan_covers_faces_and_shrinking_volume_mips() {
        for layers in 1..=256 {
            for kind in [2, 3, 4, 5, 6, 7, 8] {
                let size = Size {
                    width: layers * 13,
                    height: layers * 11,
                    depth: layers * 3,
                };
                let mut expected = Size {
                    depth: if kind == 7 { size.depth } else { 1 },
                    ..size
                };
                for level in 0..33 {
                    assert_eq!(mip_size(kind, size, level), expected);
                    expected.width = (expected.width / 2).max(1);
                    expected.height = (expected.height / 2).max(1);
                    expected.depth = (expected.depth / 2).max(1);
                }
                assert_eq!(
                    slices(kind, layers),
                    if kind == 7 {
                        1
                    } else if matches!(kind, 5 | 6) {
                        layers * 6
                    } else {
                        layers
                    }
                );
            }
        }
    }

    #[test]
    fn sample_fallback_keeps_gpu_supported_counts() {
        for available in 0..256u32 {
            for count in [2, 4, 8, 16] {
                let supported = |n: u32| available & (1 << n.trailing_zeros()) != 0;
                let expected = [16, 8, 4, 2]
                    .into_iter()
                    .find(|&n| n <= count && supported(n))
                    .unwrap_or(2);
                assert_eq!(supported_samples(count, supported), expected);
            }
        }
    }
}

// Keep the storage alias ABI identical across independent encoder modules.
#[repr(C)]
struct AliasWords([u64; 7]);

unsafe fn tex_alias_key(t: *const core::ffi::c_void) -> Alias {
    // SAFETY: The 56-byte key holds the pool, offset and 40-byte texture
    // descriptor. All fields are integers and there is no padding.
    unsafe { core::mem::transmute::<AliasWords, Alias>(alias_words(t)) }
}
