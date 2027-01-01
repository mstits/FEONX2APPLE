// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! NVN registered texture views, wrapped buffer fetches and chunk retirement.
//!
//! The renderer owns the tables and locks. Calls on registrations and view
//! sets run under g_rmu, then g_smu when consulting the owner. Package-local
//! sets may also be destroyed by the last release of an NvPkg. No renderer
//! borrow crosses a callback that can re-enter the registry.

#[cfg(test)]
#[path = "layout.rs"]
#[allow(dead_code)]
mod layout;
#[cfg(test)]
#[path = "metal_helpers.rs"]
mod metal_helpers;

use crate::{
    layout::{g_nvn_fmt_lut, nvn_tbuf_rows},
    metal_helpers::{Map, nvn_hm_clear, nvn_hm_del, nvn_hm_get, nvn_hm_put},
};
use core::{
    ffi::{c_char, c_void},
    mem::{MaybeUninit, offset_of},
    ptr::{self, null_mut},
    sync::atomic::{
        AtomicI32, AtomicU32, AtomicU64,
        Ordering::{Acquire, Relaxed, Release, SeqCst},
    },
};
use std::sync::OnceLock;

type Id = *mut c_void;
type Bytes<const N: usize> = [MaybeUninit<u8>; N];
type Key = [u32; 7];
const INLINE: usize = 8;
const MAX_WAYS: u32 = 64;
const MAX_SETS: u32 = 16_384;
const ROW_WAYS: usize = 1024;
const COPY_WAYS: usize = 64;

#[repr(C)]
struct Registration {
    ok: i32,
    package: i32,
    view: Id,
    family: Id,
    span: Id,
    rid: u64,
    family_wh: u64,
    epoch: u64,
    dirty: u64,
    rgen: u64,
    format: u32,
    used: u32,
    texture_type: u8,
    levels: u8,
    swizzle: u8,
    texture: Texture,
    descriptor: Bytes<20>,
    root: Id,
    view_id: u64,
    stamp: u64,
    layers: [Id; 5],
    layer_of: [Id; 5],
    layer_id: [u64; 5],
    alt: Id,
    alt_of: Id,
    alt_id: u64,
    alt_type: u8,
    image: Id,
    image_of: Id,
    image_id: u64,
    rows: Id,
    rows_of: Id,
    rows_id: u64,
    rows_gen: u64,
    lead: u32,
    width: u32,
    row_format: u32,
    class: u8,
    biased: u8,
    row_type: u8,
    links: Bytes<20>,
    gone: i32,
    flags: Bytes<16>,
    stand: Id,
    stand_id: u64,
    sum: u64,
    frame: u64,
    stand_type: u8,
    stand_no: u8,
    sampled: u8,
    remaining: Bytes<37>,
}

#[repr(C)]
struct Texture {
    header: Bytes<8>,
    format: i32,
    layout: Bytes<84>,
    pool: Id,
    state: Bytes<16>,
    serial: u64,
}

#[repr(C)]
struct Set {
    pool: Id,
    key: u64,
    prev: *mut Set,
    next: *mut Set,
    linked: u8,
    len: u32,
    capacity: u32,
    cursor: u32,
    keys: *mut Key,
    views: *mut Id,
    inline_keys: [Key; INLINE],
    inline_views: [Id; INLINE],
    rows: Id,
    source: Id,
    rid: u64,
    elements: u64,
    offset: u64,
}

#[repr(C)]
struct Binding {
    kind: u8,
    rw: u8,
    texture_type: u8,
    class: u8,
    registers: Bytes<6>,
    count: u16,
    sampler: Bytes<3>,
    fetch_1d: u8,
    options: Bytes<6>,
    bias: u16,
    other: Bytes<4>,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Row {
    source: Id,
    offset: u64,
    elements: u64,
    format: usize,
    rid: u64,
    view: Id,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CopySlot {
    source: Id,
    view: Id,
    epoch: u64,
    rid: u64,
}

#[repr(C)]
struct State {
    renderer: *mut u32,
    owner: *mut u32,
    registrations: *mut *mut Registration,
    count: *const i32,
    views: *mut Map,
    pools: *mut Map,
    hits: *mut u64,
    made: *mut u64,
    uncached: *mut u64,
    stands: *mut u64,
    generation: *const AtomicU64,
    rows: *mut Row,
    row_count: *mut i32,
    copies: *mut CopySlot,
    binds: *mut u64,
    created: *mut u64,
    failed: *mut u64,
    copied: *mut u64,
    bytes: *mut u64,
    fence: *const AtomicU64,
    warnings: *const AtomicI32,
    missing: *mut i32,
}
const _: () = {
    assert!(size_of::<State>() == 176);
    assert!(size_of::<Registration>() == 600 && size_of::<Texture>() == 128);
    assert!(offset_of!(Registration, texture) == 88 && offset_of!(Registration, root) == 240);
    assert!(offset_of!(Registration, layers) == 264 && offset_of!(Registration, image) == 416);
    assert!(offset_of!(Registration, rows) == 440 && offset_of!(Registration, gone) == 508);
    assert!(offset_of!(Registration, stand) == 528 && offset_of!(Registration, sampled) == 562);
    assert!(size_of::<Binding>() == 28 && offset_of!(Binding, bias) == 22);
    assert!(size_of::<Set>() == 392 && offset_of!(Set, rows) == 352);
    assert!(size_of::<Row>() == 48 && size_of::<CopySlot>() == 32);
};

#[link(name = "objc")]
unsafe extern "C" {
    fn objc_msgSend();
    fn sel_registerName(name: *const c_char) -> Id;
    fn objc_getClass(name: *const c_char) -> Id;
    fn objc_retain(obj: Id) -> Id;
    fn objc_release(obj: Id);
    fn objc_autoreleasePoolPush() -> Id;
    fn objc_autoreleasePoolPop(pool: Id);
}

// arm64 uses different registers for fixed arguments and varargs. Give
// each selector its Metal/Foundation prototype and cache it once.
macro_rules! send {
    ($receiver:expr, $name:literal $(, $ty:ty => $arg:expr)* ; $out:ty) => {{
        static SELECTOR: OnceLock<usize> = OnceLock::new();
        let selector = *SELECTOR.get_or_init(|| sel_registerName($name.as_ptr()) as usize) as Id;
        let message: unsafe extern "C-unwind" fn(Id, Id $(, $ty)*) -> $out =
            core::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        message($receiver, selector $(, $arg)*)
    }};
}

unsafe extern "C" {
    static feo_m3_views: State;
    fn os_unfair_lock_lock(lock: *mut u32);
    fn os_unfair_lock_unlock(lock: *mut u32);
    fn malloc(n: usize) -> Id;
    fn calloc(n: usize, bytes: usize) -> *mut u8;
    fn free(p: Id);
    fn dm_log(format: *const c_char, ...);
    fn own_holds_locked(o: Id) -> i32;
    fn own_gone_take_locked(list: *mut *const Id, n: *mut u32) -> i32;
    fn own_treg_hold(o: Id, delta: i32);
    fn treg_sampled_pkg_del(i: i32);
}

unsafe extern "C-unwind" {
    fn feo_m3_defer(obj: Id, keep: i32);
    fn feo_m3_res_check(obj: Id, name: *const c_char, index: i32);
    fn feo_m3_tbuf_lead(tid: i32, texture: Id) -> u32;
    fn feo_m3_tbuf_align(format: usize) -> usize;
    fn feo_m3_rows_alias(buffer: Id, offset: usize, length: usize, actual: *mut usize) -> Id;
    fn feo_m3_rows_resident(view: Id);
    fn feo_m3_rows_alloc(length: usize, offset: *mut usize) -> Id;
}

struct Guard(*mut u32);
impl Guard {
    unsafe fn acquire(lock: *mut u32) -> Self {
        unsafe { os_unfair_lock_lock(lock) };
        Self(lock)
    }
}
impl Drop for Guard {
    fn drop(&mut self) {
        unsafe { os_unfair_lock_unlock(self.0) };
    }
}

#[inline]
fn state() -> &'static State {
    unsafe { &feo_m3_views }
}
#[inline]
unsafe fn increment(value: *mut u64) -> u64 {
    unsafe {
        let old = value.read();
        value.write(old.wrapping_add(1));
        old
    }
}

unsafe fn unref(view: Id) {
    if !view.is_null() {
        unsafe {
            feo_m3_defer(view, 1);
            objc_release(view);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn treg_drop_im(r: *mut Registration) {
    unsafe {
        if !(*r).image.is_null() {
            unref((*r).image);
            (*r).image = null_mut();
            (*r).image_of = null_mut();
            (*r).image_id = 0;
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m3_drop_views(r: *mut Registration) {
    unsafe {
        if (*r).sampled != 0 {
            treg_sampled_pkg_del(r.offset_from(*state().registrations) as i32);
        }
        if !(*r).root.is_null() {
            own_treg_hold((*r).root, -1);
            (*r).root = null_mut();
        }
        if !(*r).view.is_null() {
            unref((*r).view);
            (*r).view = null_mut();
            (*r).family = null_mut();
            (*r).span = null_mut();
            (*r).view_id = 0;
            (*r).rid = 0;
            (*r).family_wh = 0;
            (*r).rgen = 0;
            (*r).format = 0;
            (*r).texture_type = 0;
            (*r).levels = 0;
            (*r).swizzle = 0;
        }
        if !(*r).alt.is_null() {
            unref((*r).alt);
            (*r).alt = null_mut();
            (*r).alt_of = null_mut();
            (*r).alt_id = 0;
        }
        if !(*r).rows.is_null() {
            // This is a weak reference. Its owning set or row slot retires it.
            (*r).rows = null_mut();
            (*r).rows_of = null_mut();
            (*r).rows_id = 0;
            (*r).rows_gen = 0;
        }
        for k in 0..5 {
            if !(*r).layers[k].is_null() {
                unref((*r).layers[k]);
                (*r).layers[k] = null_mut();
                (*r).layer_of[k] = null_mut();
                (*r).layer_id[k] = 0;
            }
        }
        treg_drop_im(r);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn treg_drop_stand(r: *mut Registration) {
    unsafe {
        if !(*r).stand.is_null() {
            unref((*r).stand);
            (*r).stand = null_mut();
            (*r).stand_id = 0;
            let live = state().stands;
            live.write(live.read().wrapping_sub(1));
        }
        (*r).stand_no = 0;
    }
}

unsafe fn root_texture(mut value: Id) -> Id {
    loop {
        let parent = unsafe { send!(value, c"parentTexture"; Id) };
        if parent.is_null() {
            return value;
        }
        value = parent;
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m3_check_views(epoch: u64) {
    let s = state();
    unsafe {
        for i in 0..*s.count {
            let r = &*(*s.registrations).add(i as usize);
            if r.ok == 0 {
                continue;
            }
            if r.gone != 0 {
                if !r.view.is_null() && *s.missing < 40 {
                    *s.missing += 1;
                    dm_log(c"[dm] [nvn-mtl] [RED] missing residency #%d: treg.gone.view slot %d still caches view %p".as_ptr(), *s.missing, i, r.view);
                }
                continue;
            }
            if !r.stand.is_null() {
                feo_m3_res_check(r.stand, c"treg.stand".as_ptr(), i);
            }
            if r.view.is_null() || r.epoch != epoch {
                continue;
            }
            feo_m3_res_check(r.view, c"treg.view".as_ptr(), i);
            if !r.alt.is_null() && r.alt_of == r.view {
                feo_m3_res_check(r.alt, c"treg.alt".as_ptr(), i);
            }
            if !r.image.is_null() && r.image_of == r.view {
                feo_m3_res_check(r.image, c"treg.im".as_ptr(), i);
            }
            let root = root_texture(r.view);
            for k in 0..5 {
                if !r.layers[k].is_null() && r.layer_of[k] == root {
                    feo_m3_res_check(r.layers[k], c"treg.palt".as_ptr(), i);
                }
            }
        }
    }
}

unsafe fn get(map: *const Map, key: u64) -> *mut Set {
    unsafe { nvn_hm_get(map, ptr::from_ref(&key).cast()).cast() }
}
unsafe fn put(map: *mut Map, key: u64, set: *mut Set) {
    unsafe { nvn_hm_put(map, ptr::from_ref(&key).cast(), set.cast()) };
}
unsafe fn remove(map: *mut Map, key: u64) -> *mut Set {
    unsafe { nvn_hm_del(map, ptr::from_ref(&key).cast()).cast() }
}

unsafe fn link(pools: *mut Map, set: *mut Set) {
    unsafe {
        if (*set).pool.is_null() || (*set).linked != 0 {
            return;
        }
        let key = (*set).pool as u64;
        let head = get(pools, key);
        (*set).prev = null_mut();
        (*set).next = head;
        if !head.is_null() {
            (*head).prev = set;
        }
        put(pools, key, set);
        (*set).linked = 1;
    }
}

unsafe fn unlink(pools: *mut Map, set: *mut Set) {
    unsafe {
        if set.is_null() || (*set).linked == 0 {
            return;
        }
        let (prev, next) = ((*set).prev, (*set).next);
        let key = (*set).pool as u64;
        if !prev.is_null() {
            (*prev).next = next;
        } else if !next.is_null() {
            put(pools, key, next);
        } else {
            remove(pools, key);
        }
        if !next.is_null() {
            (*next).prev = prev;
        }
        (*set).prev = null_mut();
        (*set).next = null_mut();
        (*set).linked = 0;
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn vc_pool_unlink(set: *mut Set) {
    unsafe { unlink(state().pools, set) };
}

unsafe fn retire(rows: Id, source: Id) {
    unsafe {
        (*state().generation).fetch_add(1, Release);
        let buffer = send!(rows, c"buffer"; Id);
        feo_m3_defer(rows, 0);
        if !buffer.is_null() && buffer != source {
            feo_m3_defer(buffer, 0);
        }
        objc_release(rows);
    }
}

impl Set {
    unsafe fn create(pool: Id) -> *mut Self {
        unsafe {
            let set = calloc(1, size_of::<Set>()).cast::<Set>();
            if !set.is_null() {
                (*set).pool = pool;
                (*set).capacity = INLINE as u32;
                (*set).keys = (&raw mut (*set).inline_keys).cast();
                (*set).views = (&raw mut (*set).inline_views).cast();
            }
            set
        }
    }

    // Inline keys and values alias the allocation itself. Use raw pointers
    // throughout mutations, so no exclusive Rust borrow invalidates those
    // self-references or spans a renderer callback.
    unsafe fn release_storage(set: *mut Self) {
        unsafe {
            if (*set).capacity > INLINE as u32 {
                free((*set).keys.cast());
                free((*set).views.cast());
            }
        }
    }

    // The common case stays inline. On allocation failure, use FIFO in the
    // existing storage just like a set that has reached its 64-way limit.
    unsafe fn grow(set: *mut Self) {
        unsafe {
            let capacity = ((*set).capacity * 2).min(MAX_WAYS);
            let keys = malloc(capacity as usize * size_of::<Key>()).cast::<Key>();
            let views = malloc(capacity as usize * size_of::<Id>()).cast::<Id>();
            if keys.is_null() || views.is_null() {
                free(keys.cast());
                free(views.cast());
                return;
            }
            ptr::copy_nonoverlapping((*set).keys, keys, (*set).len as usize);
            ptr::copy_nonoverlapping((*set).views, views, (*set).len as usize);
            Self::release_storage(set);
            (*set).keys = keys;
            (*set).views = views;
            (*set).capacity = capacity;
        }
    }

    unsafe fn reserve(set: *mut Self) -> (usize, Id) {
        unsafe {
            if (*set).len == (*set).capacity && (*set).capacity < MAX_WAYS {
                Self::grow(set);
            }
            if (*set).len < (*set).capacity {
                let index = (*set).len as usize;
                (*set).len += 1;
                (index, null_mut())
            } else {
                let index = ((*set).cursor % (*set).capacity) as usize;
                (*set).cursor = (*set).cursor.wrapping_add(1);
                (index, (*set).views.add(index).read())
            }
        }
    }

    unsafe fn find(&self, key: &Key) -> Id {
        for i in 0..self.len as usize {
            unsafe {
                let value = self.views.add(i).read();
                if !value.is_null() && &*self.keys.add(i) == key {
                    return value;
                }
            }
        }
        null_mut()
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m3_set_free(p: Id) {
    let set = p.cast::<Set>();
    if set.is_null() {
        return;
    }
    unsafe {
        for i in 0..(*set).len as usize {
            unref((*set).views.add(i).read());
        }
        Set::release_storage(set);
        if !(*set).rows.is_null() {
            retire((*set).rows, (*set).source);
        }
        free(p);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn vc_set_get(set: *const Set, key: &Key) -> Id {
    unsafe {
        let Some(set) = set.as_ref() else {
            return null_mut();
        };
        let value = set.find(key);
        if !value.is_null() {
            increment(state().hits);
        }
        value
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn vc_get(base: Id, key: &Key) -> Id {
    unsafe { vc_set_get(get(state().views, base as u64), key) }
}

unsafe fn set_for(base: Id, pool: Id) -> *mut Set {
    let s = state();
    unsafe {
        let key = base as u64;
        let old = get(s.views, key);
        if !old.is_null() {
            return old;
        }
        {
            let _owner = Guard::acquire(s.owner);
            if own_holds_locked(base) == 0 {
                return null_mut();
            }
        }
        if (*s.views).n >= MAX_SETS {
            nvn_hm_clear(s.pools, None);
            nvn_hm_clear(s.views, Some(feo_m3_set_free));
        }
        let set = Set::create(pool);
        if !set.is_null() {
            (*set).key = key;
            put(s.views, key, set);
            link(s.pools, set);
        }
        set
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m3_put(
    base: u64,
    pool: Id,
    key: &Key,
    view: Id,
    package: *mut *mut Set,
) -> i32 {
    let s = state();
    unsafe {
        increment(s.made);
        let set = if package.is_null() {
            set_for(base as Id, pool)
        } else {
            if (*package).is_null() {
                package.write(Set::create(null_mut()));
            }
            *package
        };
        if set.is_null() {
            increment(s.uncached);
            return 0;
        }
        let (i, old) = Set::reserve(set);
        unref(old);
        (*set).keys.add(i).write(*key);
        (*set).views.add(i).write(objc_retain(view));
        1
    }
}

// Deleting a slot shifts its probe chain backwards. Recheck the same index
// after each removal, including the wraparound case.
unsafe fn filter_sets(map: *mut Map, mut remove_if: impl FnMut(*mut Set, u64) -> bool) {
    let mut i = 0;
    unsafe {
        while i < (*map).cap as usize {
            let set = (*map).vals.add(i).read().cast::<Set>();
            if set.is_null() || !remove_if(set, (*map).keys.cast::<u64>().add(i).read_unaligned()) {
                i += 1;
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m3_commit_views() {
    let s = state();
    unsafe {
        let _renderer = Guard::acquire(s.renderer);
        let mut first: *mut Set = null_mut();
        {
            let _owner = Guard::acquire(s.owner);
            let (mut gone, mut count) = (ptr::null(), 0);
            let overflow = own_gone_take_locked(&mut gone, &mut count) != 0;
            if (*s.views).n == 0 {
                return;
            }
            // Reuse the detached pool links. No allocation under g_smu and
            // no ARC releases until the owner lock has been dropped.
            let mut tail = &raw mut first;
            let mut detach = |set: *mut Set, key: u64| {
                if set.is_null() || own_holds_locked(key as Id) != 0 {
                    return false;
                }
                unlink(s.pools, set);
                remove(s.views, key);
                tail.write(set);
                tail = &raw mut (*set).next;
                true
            };
            if overflow {
                filter_sets(s.views, detach);
            } else {
                for i in 0..count as usize {
                    let key = gone.add(i).read() as u64;
                    detach(get(s.views, key), key);
                }
            }
        }
        free_chain(first);
    }
}

unsafe fn free_chain(mut set: *mut Set) {
    unsafe {
        while !set.is_null() {
            let next = (*set).next;
            (*set).next = null_mut();
            feo_m3_set_free(set.cast());
            set = next;
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn vc_drop_pool(pool: Id) {
    let s = state();
    unsafe {
        tb2_gone_clear();
        let mut set = remove(s.pools, pool as u64);
        while !set.is_null() {
            let next = (*set).next;
            (*set).prev = null_mut();
            (*set).next = null_mut();
            (*set).linked = 0;
            remove(s.views, (*set).key);
            feo_m3_set_free(set.cast());
            set = next;
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_vc_stats(n: *mut u32, hits: *mut u64, made: *mut u64, uncached: *mut u64) {
    let s = state();
    unsafe {
        let _lock = Guard::acquire(s.renderer);
        *n = (*s.views).n;
        *hits = *s.hits;
        *made = *s.made;
        *uncached = *s.uncached;
    }
}

#[unsafe(no_mangle)]
extern "C" fn tbuf_view_format(format: usize, class: i32) -> usize {
    // Preserve raw 32-bit texel bits for shaders declaring float fetches.
    match (class, format) {
        (0, 53 | 54) => 55,
        (0, 103 | 104) => 105,
        (0, 123 | 124) => 125,
        _ => format,
    }
}

impl Row {
    fn index(&self) -> usize {
        let hash = (self.source as u64 >> 4)
            ^ self.offset.wrapping_mul(0x9e37_79b9_7f4a_7c15)
            ^ self.elements.wrapping_mul(31)
            ^ self.format as u64;
        (hash >> 7) as usize & (ROW_WAYS - 1)
    }
    fn matches(&self, other: &Row) -> bool {
        !self.view.is_null()
            && self.source == other.source
            && self.offset == other.offset
            && self.elements == other.elements
            && self.format == other.format
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m3_drop_buffers(buffers: *const Id, count: i32) {
    let s = state();
    unsafe {
        if *s.row_count == 0 || count == 0 {
            return;
        }
        let list = if count > 0 {
            core::slice::from_raw_parts(buffers, count as usize)
        } else {
            &[]
        };
        for i in 0..ROW_WAYS {
            let slot = s.rows.add(i);
            let row = slot.read();
            if !row.view.is_null() && (count < 0 || list.contains(&row.source)) {
                retire(row.view, row.source);
                slot.write(Row::default());
                *s.row_count -= 1;
            }
        }
        if count < 0 {
            *s.row_count = 0;
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn tb2_gone_clear() {
    unsafe { feo_m3_drop_buffers(ptr::null(), -1) };
}

struct Owned(Id);
impl Drop for Owned {
    fn drop(&mut self) {
        unsafe { objc_release(self.0) };
    }
}

#[repr(transparent)]
struct ResourceId(u64);

#[derive(Default, Clone, Copy)]
struct Shape {
    width: u32,
    height: u32,
    pitch: u32,
}

impl Shape {
    fn size(self) -> usize {
        self.height as usize * self.pitch as usize
    }

    fn fit(&mut self, length: usize, offset: usize) -> bool {
        // A second mapping failed. Retain complete rows without walking a
        // long tail one row at a time.
        let available = length.saturating_sub(offset);
        if self.pitch == 0 || available < self.pitch as usize {
            return false;
        }
        self.height = (self.height as usize).min(available / self.pitch as usize) as u32;
        true
    }

    // Returns a +1 Metal view. A persistent slot owns it directly, whereas
    // a staged copy transfers ownership to the submission's deferred list.
    unsafe fn new_view(self, source: Id, offset: usize, format: usize) -> Id {
        unsafe {
            let class = objc_getClass(c"MTLTextureDescriptor".as_ptr());
            let descriptor = send!(class, c"texture2DDescriptorWithPixelFormat:width:height:mipmapped:",
                usize => format, usize => self.width as usize, usize => self.height as usize, bool => false; Id);
            let options = send!(source, c"resourceOptions"; usize);
            send!(descriptor, c"setResourceOptions:", usize => options; ());
            send!(descriptor, c"setUsage:", usize => 1; ());
            send!(source, c"newTextureWithDescriptor:offset:bytesPerRow:",
                Id => descriptor, usize => offset, usize => self.pitch as usize; Id)
        }
    }
}

unsafe fn warn_once(index: usize) -> bool {
    unsafe { (*state().warnings.add(index)).fetch_add(1, Relaxed) == 0 }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn tbuf_rows_copy(
    texture: Id,
    source: Id,
    offset: usize,
    format: usize,
    width: u32,
    height: u32,
    pitch: u32,
    alignment: usize,
    rid: *mut u64,
) -> Id {
    let s = state();
    unsafe {
        let length = send!(source, c"length"; usize);
        if offset >= length || alignment == 0 {
            return null_mut();
        }
        // Querying contents of private storage is itself a validation error.
        let contents = if send!(source, c"storageMode"; usize) == 2 {
            ptr::null()
        } else {
            send!(source, c"contents"; *const u8)
        };
        if contents.is_null() {
            if warn_once(137) {
                dm_log(c"[dm] [nvn-mtl] [RED] texture buffer at pool offset %#zx (not a multiple of the %lu-byte linear-texture alignment) in a pool the CPU cannot access: the slot reads 0".as_ptr(), offset, alignment);
            }
            return null_mut();
        }
        let slot = s.copies.add((texture as usize >> 4) & (COPY_WAYS - 1));
        let epoch = (*s.fence).load(SeqCst).wrapping_add(1);
        if (*slot).source == texture && (*slot).epoch == epoch {
            rid.write((*slot).rid);
            return (*slot).view;
        }
        let shape = Shape {
            width,
            height,
            pitch,
        };
        let need = shape.size();
        let bytes = need.min(length - offset);
        let extra = if alignment > 256 { alignment } else { 0 };
        let mut start = 0;
        let arena = Owned(feo_m3_rows_alloc(need + extra, &mut start));
        let start = start.next_multiple_of(alignment);
        let dest = send!(arena.0, c"contents"; *mut u8).add(start);
        ptr::copy_nonoverlapping(contents.add(offset), dest, bytes);
        ptr::write_bytes(dest.add(bytes), 0, need - bytes);
        let view = Owned(shape.new_view(arena.0, start, format));
        if view.0.is_null() {
            if warn_once(138) {
                dm_log(c"[dm] [nvn-mtl] [RED] cannot make the aligned 2D rows of a texture buffer (%ux%u, row %u, pool offset %#zx)".as_ptr(), width, height, pitch, offset);
            }
            return null_mut();
        }
        feo_m3_defer(view.0, 0);
        let id = send!(view.0, c"gpuResourceID"; ResourceId).0;
        slot.write(CopySlot {
            source: texture,
            view: view.0,
            epoch,
            rid: id,
        });
        rid.write(id);
        if increment(s.copied) == 0 {
            dm_log(c"[dm] [nvn-mtl] texture buffer at pool offset %#zx (not a multiple of the %lu-byte linear-texture alignment) read through aligned rows %ux%u of %u bytes (first case)".as_ptr(), offset, alignment, width, height, pitch);
        }
        *s.bytes = (*s.bytes).wrapping_add(bytes as u64);
        view.0
    }
}

unsafe fn registration(id: i32) -> *mut Registration {
    let s = state();
    unsafe {
        if id >= 0 && id < *s.count {
            let r = (*s.registrations).add(id as usize);
            if (*r).ok != 0 {
                return r;
            }
        }
    }
    null_mut()
}

struct Resolved {
    view: Id,
    rid: u64,
    persistent: bool,
}
impl Resolved {
    fn cached(view: Id, rid: u64) -> Self {
        Self {
            view,
            rid,
            persistent: true,
        }
    }
}

unsafe fn resolve_rows(
    tid: i32,
    texture: Id,
    class: i32,
    bias: *mut u32,
    lead: u32,
    width: u64,
) -> Option<Resolved> {
    let s = state();
    unsafe {
        let reg = registration(tid);
        if reg.is_null() {
            return None;
        }
        let format = (*reg).texture.format;
        let pool = (*reg).texture.pool;
        let info = g_nvn_fmt_lut.get(format as usize);
        let bpb = info.map_or(0, |f| f.bpb as u32);
        let pixel = send!(texture, c"pixelFormat"; usize);
        let vf = tbuf_view_format(pixel, class);
        let root = root_texture(texture);
        let buffer = send!(root, c"buffer"; Id);
        let base = send!(root, c"bufferOffset"; u64);
        let (offset, elements) = if bias.is_null() {
            (
                base.wrapping_add(lead as u64 * bpb as u64),
                width.wrapping_sub(lead as u64),
            )
        } else {
            bias.write(lead);
            (base, width)
        };
        let mut row = Row {
            source: buffer,
            offset,
            elements,
            format: vf,
            ..Row::default()
        };
        let slot = s.rows.add(row.index());
        if (*slot).matches(&row) {
            return Some(Resolved::cached((*slot).view, (*slot).rid));
        }
        let old = get(s.views, root as u64);
        if !old.is_null()
            && !(*old).rows.is_null()
            && (*old).source == buffer
            && (*old).offset == offset
            && (*old).elements == elements
            && send!((*old).rows, c"pixelFormat"; usize) == vf
        {
            return Some(Resolved::cached((*old).rows, (*old).rid));
        }

        let alignment = feo_m3_tbuf_align(pixel);
        let mut shape = Shape::default();
        let rows = !buffer.is_null()
            && alignment != 0
            && info.is_some_and(|f| f.bw == 1 && f.bh == 1)
            && nvn_tbuf_rows(
                elements as u32 as u64,
                bpb,
                alignment as u32,
                &mut shape.width,
                &mut shape.height,
                &mut shape.pitch,
            ) != 0;
        if !rows || !(offset as usize).is_multiple_of(alignment) {
            if rows {
                let mut rid = 0;
                let view = tbuf_rows_copy(
                    texture,
                    buffer,
                    offset as usize,
                    vf,
                    shape.width,
                    shape.height,
                    shape.pitch,
                    alignment,
                    &mut rid,
                );
                if !view.is_null() {
                    return Some(Resolved {
                        view,
                        rid,
                        persistent: false,
                    });
                }
            }
            if increment(s.failed) == 0 {
                dm_log(c"[dm] [nvn-mtl] [RED] texture buffer (texture ID %d, %llu elements of format %#x at pool offset %llu) has no 2D-row form for a wrapped 1D fetch: the slot reads 0".as_ptr(), tid, elements, format as u32, offset);
            }
            return None;
        }

        // The last row may cross the buffer end. The second mapping keeps
        // the same backing and supplies the missing zero-filled tail.
        let length = send!(buffer, c"length"; usize);
        let mut actual = offset as usize;
        let mut alias = Owned(null_mut());
        let mut source = buffer;
        if shape.size() > length.saturating_sub(actual) {
            alias.0 = feo_m3_rows_alias(buffer, offset as usize, shape.size(), &mut actual);
            if !alias.0.is_null() {
                source = alias.0;
            } else {
                if warn_once(193) {
                    dm_log(c"[dm] [nvn-mtl] [RED] the last 2D row of a texture buffer (%ux%u, row %u) ends past its pool's buffer (offset %#llx of %#lx), which cannot be mapped again: its elements read 0".as_ptr(), shape.width, shape.height, shape.pitch, offset, length);
                }
                if !shape.fit(length, offset as usize) {
                    return None;
                }
            }
        }
        let view = shape.new_view(source, actual, vf);
        if view.is_null() {
            if increment(s.failed) == 0 {
                dm_log(c"[dm] [nvn-mtl] [RED] cannot create the 2D-row form of a texture buffer: %ux%u format %lu row %u bytes at pool offset %llu".as_ptr(), shape.width, shape.height, pixel, shape.pitch, offset);
            }
            if source != buffer {
                feo_m3_defer(source, 0);
            }
            return None;
        }
        if increment(s.created) == 0 {
            dm_log(c"[dm] [nvn-mtl] texture buffer read by wrapped 1D fetches: bound as %ux%u rows of %u bytes (texture ID %d, %llu elements; first case)".as_ptr(), shape.width, shape.height, shape.pitch, tid, elements);
        }
        feo_m3_rows_resident(view);
        let rid = send!(view, c"gpuResourceID"; ResourceId).0;
        let set = set_for(root, pool);
        if !set.is_null() {
            if !(*set).rows.is_null() {
                retire((*set).rows, (*set).source);
            }
            (*set).rows = view;
            (*set).source = buffer;
            (*set).offset = offset;
            (*set).rid = rid;
            (*set).elements = elements;
        } else {
            if (*slot).view.is_null() {
                *s.row_count += 1;
            } else {
                retire((*slot).view, (*slot).source);
            }
            row.view = view;
            row.rid = rid;
            slot.write(row);
        }
        Some(Resolved::cached(view, rid))
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn tbuf_as_2d(
    tid: i32,
    texture: Id,
    class: i32,
    rid: *mut u64,
    bias: *mut u32,
) -> Id {
    unsafe {
        if registration(tid).is_null() {
            return null_mut();
        }
        let lead = feo_m3_tbuf_lead(tid, texture);
        let width = send!(texture, c"width"; u64);
        let Some(result) = resolve_rows(tid, texture, class, bias, lead, width) else {
            return null_mut();
        };
        increment(state().binds);
        rid.write(result.rid);
        result.view
    }
}

impl Binding {
    unsafe fn bias_at(&self, table: *mut u32, k: i32) -> *mut u32 {
        if table.is_null() || self.bias == 0 {
            return null_mut();
        }
        unsafe { table.offset(self.bias as isize - 1 + k as isize) }
    }

    unsafe fn publish(&self, output: *mut u32, lead: u32, width: u32) {
        if !output.is_null() {
            unsafe {
                output.write(lead);
                output.add(self.count.max(1) as usize).write(width);
            }
        }
    }
}

impl Registration {
    #[inline]
    fn current_rows(&self, texture: Id, class: u8, biased: bool, generation: &AtomicU64) -> bool {
        !self.rows.is_null()
            && self.rows_of == texture
            && self.class == class
            && self.biased == u8::from(biased)
            && self.rows_gen == generation.load(Acquire)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn tbuf_rows_fast(
    tid: i32,
    texture: Id,
    binding: &Binding,
    k: i32,
    table: *mut u32,
    rid: *mut u64,
    out_type: *mut u8,
    out_format: *mut u32,
) -> Id {
    let s = state();
    unsafe {
        let bias = binding.bias_at(table, k);
        let reg = registration(tid);
        if let Some(r) = reg.as_ref()
            && r.current_rows(texture, binding.class, !bias.is_null(), &*s.generation)
        {
            binding.publish(bias, r.lead, r.width);
            rid.write(r.rows_id);
            if !out_type.is_null() {
                out_type.write(r.row_type);
            }
            if !out_format.is_null() {
                out_format.write(r.row_format);
            }
            increment(s.binds);
            return r.rows;
        }
        if texture.is_null() {
            return null_mut();
        }
        let mut view = texture;
        let mut cache = false;
        let mut width = 0;
        if binding.texture_type == 2
            && (binding.fetch_1d != 0 || binding.kind == 13)
            && send!(texture, c"textureType"; usize) == 9
        {
            let lead = feo_m3_tbuf_lead(tid, texture);
            let source_width = send!(texture, c"width"; u64);
            if !bias.is_null() {
                width = source_width.wrapping_sub(lead as u64) as u32;
                bias.add(binding.count.max(1) as usize).write(width);
            }
            let Some(result) =
                resolve_rows(tid, texture, binding.class as i32, bias, lead, source_width)
            else {
                return null_mut();
            };
            rid.write(result.rid);
            increment(s.binds);
            view = result.view;
            cache = result.persistent;
        }
        let tt = if cache || !out_type.is_null() {
            send!(view, c"textureType"; usize) as u8
        } else {
            0
        };
        let pf = if cache || !out_format.is_null() {
            send!(view, c"pixelFormat"; usize) as u32
        } else {
            0
        };
        if cache {
            let r = registration(tid);
            if !r.is_null() {
                (*r).rows = view;
                (*r).rows_of = texture;
                (*r).rows_id = rid.read();
                (*r).rows_gen = (*s.generation).load(Acquire);
                (*r).lead = if bias.is_null() { 0 } else { bias.read() };
                (*r).width = width;
                (*r).class = binding.class;
                (*r).biased = u8::from(!bias.is_null());
                (*r).row_type = tt;
                (*r).row_format = pf;
            }
        }
        if !out_type.is_null() {
            out_type.write(tt);
        }
        if !out_format.is_null() {
            out_format.write(pf);
        }
        view
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_tb2_stats(
    binds: *mut u64,
    made: *mut u64,
    failed: *mut u64,
    copied: *mut u64,
    bytes: *mut u64,
) {
    let s = state();
    unsafe {
        *binds = *s.binds;
        *made = *s.created;
        *failed = *s.failed;
        *copied = *s.copied;
        *bytes = *s.bytes;
    }
}

// Large pools start as stride chunks. Raw global memory or an unbounded
// indirect buffer may need one contiguous allocation instead. Revalidate
// the pool after each unlocked wait, every drop and the residency commit.
const BIG_MAX: usize = 32;
const INDIRECT_LIMIT: u64 = 64 << 20;
#[repr(C)]
struct Big {
    lo: u64,
    hi: u64,
    start: u64,
    end: u64,
    memory: Id,
    chunks: *mut i32,
    full: i32,
    has_chunks: i32,
    flags: u32,
}
#[repr(C)]
struct Pool {
    bounds: Bytes<24>,
    buffer: Id,
    gpu: u64,
    key: Id,
    info: Bytes<24>,
    reach: i32,
    counters: Bytes<28>,
}

#[repr(C)]
struct Chunks {
    mutex: *mut u32,
    retire_lock: *mut u32,
    retired: *const Id,
    retired_count: *const AtomicU32,
    large_count: *const AtomicU32,
    chunked_count: *const AtomicU32,
    force: *const i32,
    device: *const Id,
    big: *mut Big,
    big_count: *const i32,
    pools: *const *const Pool,
    pool_count: *const i32,
    by_memory: unsafe extern "C" fn(Id) -> i32,
    meets: unsafe extern "C" fn(u64, u64) -> i32,
    resident: unsafe extern "C-unwind" fn(i32),
    full: unsafe extern "C-unwind" fn(*mut Big, *const c_char) -> i32,
    create: unsafe extern "C-unwind" fn(*mut Big, u64, u64, u64, i32) -> i32,
    take: unsafe extern "C-unwind" fn(*mut Big, Id),
    note: unsafe extern "C-unwind" fn(Id),
    release: unsafe extern "C-unwind" fn(Id),
    remove: unsafe extern "C-unwind" fn(Id),
    commit: unsafe extern "C-unwind" fn(),
    drain: unsafe extern "C-unwind" fn(),
    drain_buffers: unsafe extern "C-unwind" fn(Id),
    root_buffer: unsafe extern "C-unwind" fn(Id) -> Id,
    bump: unsafe extern "C-unwind" fn(i32, i32),
}
#[repr(C)]
#[derive(Clone, Copy)]
struct Alias([u64; 7]);
const _: () = {
    assert!(size_of::<Big>() == 64 && offset_of!(Big, full) == 48);
    assert!(size_of::<Pool>() == 104 && offset_of!(Pool, reach) == 72);
    assert!(size_of::<Chunks>() == 208);
};

type Ref = *const c_void;
#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(value: Ref);
    fn CFSetCreateMutable(allocator: Ref, capacity: isize, callbacks: Ref) -> Id;
    fn CFSetAddValue(set: Id, value: Ref);
    fn CFSetContainsValue(set: Ref, value: Ref) -> u8;
}
unsafe extern "C" {
    static feo_m3_chunks: Chunks;
    fn big_bbuf_bound(addr: u64, lo: u64, hi: u64, start: *mut u64, end: *mut u64) -> i32;
    fn tex_object_pinned(object: Id) -> i32;
    fn own_alias_del_locked(alias: *const Alias) -> i32;
}
unsafe extern "C-unwind" {
    fn feo_m3_collect(context: Id);
    fn feo_m3_await_gpu() -> i32;
}

#[inline]
fn chunks() -> &'static Chunks {
    unsafe { &feo_m3_chunks }
}

struct Autorelease(Id);
impl Autorelease {
    fn new() -> Self {
        Self(unsafe { objc_autoreleasePoolPush() })
    }
}
impl Drop for Autorelease {
    fn drop(&mut self) {
        unsafe { objc_autoreleasePoolPop(self.0) };
    }
}

struct Addresses(Id);
impl Addresses {
    fn new(cap: usize) -> Self {
        Self(unsafe { CFSetCreateMutable(ptr::null(), cap as isize, ptr::null()) })
    }
    fn contains(&self, address: Id) -> bool {
        !self.0.is_null()
            && !address.is_null()
            && unsafe { CFSetContainsValue(self.0, address) != 0 }
    }
    fn insert(&self, address: Id) {
        if !self.0.is_null() {
            unsafe { CFSetAddValue(self.0, address) };
        }
    }
}
impl Drop for Addresses {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CFRelease(self.0) };
        }
    }
}

struct Retiring {
    buffers: Addresses,
    objects: Addresses,
    serials: Map,
    aliases: Vec<Alias>,
}
impl Drop for Retiring {
    fn drop(&mut self) {
        unsafe {
            free(self.serials.keys.cast());
            free(self.serials.vals.cast());
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m3_take_texture(
    context: Id,
    key: *const Alias,
    object: Id,
    root: Id,
) -> i32 {
    unsafe {
        let pending = &mut *context.cast::<Retiring>();
        if !pending.buffers.contains(root) || tex_object_pinned(object) != 0 {
            return 0;
        }
        pending.objects.insert(object);
        if !key.is_null() && pending.aliases.try_reserve(1).is_ok() {
            pending.aliases.push(key.read());
        }
        1
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m3_lost(context: Id, serial: u64) {
    unsafe {
        let pending = &mut *context.cast::<Retiring>();
        nvn_hm_put(
            &mut pending.serials,
            ptr::from_ref(&serial).cast(),
            ptr::dangling_mut::<u8>().cast(),
        );
    }
}

unsafe fn count(array: Id) -> usize {
    unsafe { send!(array, c"count"; usize) }
}
unsafe fn element(array: Id, index: usize) -> Id {
    unsafe { send!(array, c"objectAtIndex:", usize => index; Id) }
}

unsafe fn drop_chunks(array: Id, drained: bool) {
    let _pool = Autorelease::new();
    let s = state();
    let c = chunks();
    unsafe {
        let len = count(array);
        if len == 0 {
            return;
        }
        let mut pending = Retiring {
            buffers: Addresses::new(len),
            objects: Addresses::new(0),
            serials: Map {
                keys: null_mut(),
                vals: null_mut(),
                klen: 8,
                cap: 0,
                n: 0,
            },
            aliases: Vec::new(),
        };
        if pending.buffers.0.is_null() {
            return;
        }
        for i in 0..len {
            pending.buffers.insert(element(array, i));
        }
        {
            let _renderer = Guard::acquire(s.renderer);
            {
                let _owner = Guard::acquire(s.owner);
                feo_m3_collect((&raw mut pending).cast());
                for key in &pending.aliases {
                    own_alias_del_locked(key);
                }
            }
            for i in 0..*s.count {
                let r = (*s.registrations).add(i as usize);
                if (*r).ok == 0 {
                    continue;
                }
                let serial = (*r).texture.serial;
                if (serial != 0 && !get(&pending.serials, serial).is_null())
                    || (!(*r).view.is_null()
                        && pending.buffers.contains((c.root_buffer)((*r).view)))
                {
                    feo_m3_drop_views(r);
                    (c.bump)(i, 0);
                }
            }
            filter_sets(s.views, |set, key| {
                if pending.objects.contains(key as Id)
                    || (!(*set).rows.is_null() && pending.buffers.contains((*set).source))
                {
                    unlink(s.pools, set);
                    remove(s.views, key);
                    feo_m3_set_free(set.cast());
                    true
                } else {
                    false
                }
            });
            // Reuse the set built for the owner walk. Checking each cached
            // row against every retired buffer was quadratic in large pools.
            if *s.row_count != 0 {
                for i in 0..ROW_WAYS {
                    let slot = s.rows.add(i);
                    let row = slot.read();
                    if !row.view.is_null() && pending.buffers.contains(row.source) {
                        retire(row.view, row.source);
                        slot.write(Row::default());
                        *s.row_count -= 1;
                    }
                }
            }
        }
        if drained {
            (c.drain_buffers)(pending.buffers.0);
        }
    }
}

impl Chunks {
    unsafe fn retire_to(&self, dest: Id) -> Owned {
        unsafe {
            let _lock = Guard::acquire(self.retire_lock);
            let source = *self.retired;
            let mut copy = null_mut();
            if count(source) != 0 {
                if dest.is_null() {
                    copy = send!(source, c"copy"; Id);
                } else {
                    send!(dest, c"addObjectsFromArray:", Id => source; ());
                }
                send!(source, c"removeAllObjects"; ());
            }
            (*self.retired_count).store(0, Release);
            Owned(copy)
        }
    }

    unsafe fn pending(&self, mem: Id) -> Option<*mut Big> {
        unsafe {
            let i = (self.by_memory)(mem);
            if i < 0 {
                return None;
            }
            let b = self.big.add(i as usize);
            ((*b).full == 0).then_some(b)
        }
    }

    unsafe fn lookup(&self, address: u64) -> Option<*const Big> {
        unsafe {
            for i in 0..*self.big_count {
                let b = self.big.add(i as usize);
                if ((*b).lo..(*b).hi).contains(&address) {
                    return ((*b).full == 0).then_some(b.cast_const());
                }
            }
        }
        None
    }

    unsafe fn remove_chunks(&self, b: *mut Big, removed: Id, drained: bool) {
        unsafe {
            if !b.is_null() {
                (self.take)(b, removed);
            }
            if !drained && count(removed) != 0 {
                (self.note)(removed);
                (self.release)(removed);
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m3_flush_chunks() {
    let c = chunks();
    unsafe {
        if (*c.retired_count).load(Acquire) != 0 {
            let buffers = c.retire_to(null_mut());
            if count(buffers.0) != 0 {
                drop_chunks(buffers.0, false);
            }
        }
    }
}

unsafe fn new_list() -> Owned {
    unsafe { Owned(send!(objc_getClass(c"NSMutableArray".as_ptr()), c"new"; Id)) }
}

unsafe fn retire_before_promotion(mem: Id, drained: bool) -> Option<(usize, u64)> {
    // End the autorelease pool and release all local references before the
    // residency commit so the old chunks do not double the wired footprint.
    let _pool = Autorelease::new();
    let c = chunks();
    unsafe {
        let old = new_list();
        c.retire_to(old.0);
        {
            let guard = Guard::acquire(c.mutex);
            if c.pending(mem).is_none() {
                drop(guard);
                if count(old.0) != 0 {
                    drop_chunks(old.0, drained);
                }
                return None;
            }
            for i in 0..*c.pool_count {
                let p = &*(*c.pools).add(i as usize);
                if p.key == mem && p.reach != 0 && !p.buffer.is_null() {
                    send!(old.0, c"addObject:", Id => p.buffer; ());
                }
            }
        }
        if count(old.0) != 0 {
            drop_chunks(old.0, drained);
        }
        let removed = new_list();
        {
            let _guard = Guard::acquire(c.mutex);
            let b = c.pending(mem).unwrap_or(null_mut());
            c.remove_chunks(b, removed.0, drained);
        }
        let n = count(removed.0);
        let mut bytes = 0u64;
        for i in 0..n {
            bytes = bytes.wrapping_add(send!(element(removed.0, i), c"length"; u64));
        }
        if drained {
            for list in [removed.0, old.0] {
                for i in 0..count(list) {
                    (c.remove)(element(list, i));
                }
            }
        }
        drop(old);
        drop(removed);
        Some((n, bytes))
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m3_promote(mem: Id, why: *const c_char) {
    static LOGGED: AtomicU32 = AtomicU32::new(0);
    let _pool = Autorelease::new();
    let c = chunks();
    unsafe {
        {
            let _guard = Guard::acquire(c.mutex);
            let Some(b) = c.pending(mem) else { return };
            if (*b).has_chunks == 0 {
                let index = (c.full)(b, why);
                if index >= 0 {
                    (c.resident)(index);
                }
                return;
            }
        }
        let drained = feo_m3_await_gpu() != 0;
        if drained {
            (c.drain)();
        }
        let Some((n, bytes)) = retire_before_promotion(mem, drained) else {
            return;
        };
        if drained {
            (c.commit)();
        }
        let _guard = Guard::acquire(c.mutex);
        let Some(b) = c.pending(mem) else { return };
        let index = (c.create)(b, (*b).start, (*b).end, (*b).end, 0);
        if index >= 0 {
            (*b).full = index + 1;
            let strays = new_list();
            c.remove_chunks(b, strays.0, false);
            (c.resident)((*b).full - 1);
            if LOGGED.fetch_add(1, Relaxed) < 16 {
                let reason = if why.is_null() {
                    c"unknown length".as_ptr()
                } else {
                    why
                };
                let action = if drained {
                    c"retired"
                } else {
                    c"defer-retiring"
                };
                dm_log(c"[dm] [nvn-mtl] memory pool %p+%llu MB: one buffer of the whole pool (%s); %s %llu prior chunks (%llu MB)".as_ptr(),
                    (*b).memory, ((*b).hi - (*b).lo) >> 20, reason, action.as_ptr(), n as u64, bytes >> 20);
            }
        }
    }
}

impl Big {
    unsafe fn bound(&self, address: u64) -> Option<u64> {
        let (mut start, mut end) = (0, 0);
        let bounded = unsafe { big_bbuf_bound(address, self.lo, self.hi, &mut start, &mut end) };
        (bounded != 0).then_some(end.wrapping_sub(address))
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn big_chunk_mem_for_addr(address: u64) -> Id {
    let c = chunks();
    unsafe {
        if address == 0 || (*c.chunked_count).load(Relaxed) == 0 {
            return null_mut();
        }
        let _lock = Guard::acquire(c.mutex);
        if let Some(b) = c.lookup(address)
            && (*b).has_chunks != 0
            && (*b).bound(address).is_none()
        {
            return (*b).memory;
        }
        null_mut()
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn big_prepare_addr(address: u64, why: *const c_char) {
    unsafe {
        let mem = big_chunk_mem_for_addr(address);
        if !mem.is_null() {
            feo_m3_promote(mem, why);
        }
    }
}

fn resolve_indirect(force: i32, working_set: u64) -> bool {
    match force {
        ..0 => working_set != 0 && working_set < (6 << 30),
        0 => false,
        _ => true,
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn big_ind_should_resolve(address: u64) -> i32 {
    let c = chunks();
    unsafe {
        if address == 0 || (*c.large_count).load(Relaxed) == 0 {
            return 0;
        }
        let force = *c.force;
        let budget = if force < 0 {
            send!(*c.device, c"recommendedMaxWorkingSetSize"; u64)
        } else {
            0
        };
        if !resolve_indirect(force, budget) {
            return 0;
        }
        let _lock = Guard::acquire(c.mutex);
        i32::from(c.lookup(address).is_some_and(|b| {
            (*b).bound(address)
                .is_none_or(|bytes| bytes > INDIRECT_LIMIT)
        }))
    }
}

unsafe fn visit_chunked(mut visit: impl FnMut(Id) -> bool) -> bool {
    let c = chunks();
    unsafe {
        if (*c.chunked_count).load(Relaxed) == 0 {
            return false;
        }
        let _lock = Guard::acquire(c.mutex);
        for i in 0..(*c.big_count).min(BIG_MAX as i32) {
            let b = &*c.big.add(i as usize);
            if b.full == 0 && b.has_chunks != 0 && (c.meets)(b.lo, b.hi) != 0 && visit(b.memory) {
                return true;
            }
        }
        false
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn big_gmem_needs_promote() -> i32 {
    unsafe { i32::from(visit_chunked(|_| true)) }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn big_prepare_gmem() {
    let mut hits = [null_mut(); BIG_MAX];
    let mut n = 0;
    unsafe {
        visit_chunked(|mem| {
            hits[n] = mem;
            n += 1;
            false
        });
        for &mem in &hits[..n] {
            feo_m3_promote(mem, c"raw global memory's pool table".as_ptr());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token(n: usize) -> Id {
        ptr::without_provenance_mut(n)
    }
    fn empty_map() -> Map {
        Map {
            keys: null_mut(),
            vals: null_mut(),
            klen: 8,
            cap: 0,
            n: 0,
        }
    }
    unsafe fn release_map(map: Map) {
        unsafe {
            free(map.keys.cast());
            free(map.vals.cast());
        }
    }

    #[test]
    fn inline_growth_and_fifo_preserve_all_key_bytes() {
        for round in 0..256 {
            unsafe {
                let set = Set::create(null_mut());
                assert!(!set.is_null());
                let mut expected = Vec::new();
                for n in 1..=80 + round {
                    let key = [
                        round as u32,
                        1,
                        2,
                        3,
                        4,
                        5,
                        (n as u32).rotate_left(round as u32),
                    ];
                    let (i, evicted) = Set::reserve(set);
                    assert_eq!(i, (n - 1) % 64);
                    assert_eq!(evicted, token(n.saturating_sub(64)));
                    let value = token(n);
                    (*set).keys.add(i).write(key);
                    (*set).views.add(i).write(value);
                    if expected.len() == 64 {
                        let removed = expected.remove(0);
                        assert!((*set).find(&removed).is_null());
                    }
                    expected.push(key);
                    assert_eq!((*set).find(&key), value);
                }
                for (i, key) in expected.iter().enumerate() {
                    assert_eq!((*set).find(key), token(17 + round + i));
                }
                Set::release_storage(set);
                free(set.cast());
            }
        }
    }

    #[test]
    fn pool_lists_survive_backward_shift_deletion() {
        for round in 0..256usize {
            let mut pools = empty_map();
            let mut views = empty_map();
            let n = round + 37;
            let ways = round % 11 + 1;
            let pool = |i| token(i % ways + 1);
            unsafe {
                for i in 1..=n {
                    let set = Set::create(pool(i));
                    (*set).key = i as u64;
                    put(&mut views, i as u64, set);
                    link(&mut pools, set);
                }
                let remove_id = |i: usize| (i + round) % 7 < 4;
                let map = &raw mut views;
                filter_sets(map, |set, key| {
                    if !remove_id(key as usize) {
                        return false;
                    }
                    unlink(&mut pools, set);
                    assert_eq!(remove(map, key), set);
                    free(set.cast());
                    true
                });
                let mut total = 0;
                for group in 0..ways {
                    let mut previous = null_mut();
                    let mut set = get(&pools, pool(group) as u64);
                    for i in (1..=n)
                        .rev()
                        .filter(|&i| i % ways == group && !remove_id(i))
                    {
                        assert_eq!(set, get(&views, i as u64));
                        assert!(!set.is_null());
                        assert_eq!((*set).prev, previous);
                        previous = set;
                        set = (*set).next;
                        total += 1;
                    }
                    assert!(set.is_null());
                }
                assert_eq!(total, views.n);
                filter_sets(map, |set, key| {
                    unlink(&mut pools, set);
                    remove(map, key);
                    free(set.cast());
                    true
                });
                assert_eq!((views.n, pools.n), (0, 0));
                release_map(views);
                release_map(pools);
            }
        }
    }

    #[test]
    fn wrapped_rows_respect_format_bias_and_generation() {
        for format in 0..=255 {
            for class in 0..=3 {
                let actual = tbuf_view_format(format, class);
                let target = [55, 105, 125]
                    .into_iter()
                    .find(|&f| f == format + 1 || f == format + 2);
                assert_eq!(
                    actual,
                    if class == 0 {
                        target.unwrap_or(format)
                    } else {
                        format
                    }
                );
            }
            let mut r: Registration = unsafe { core::mem::zeroed() };
            let mut binding: Binding = unsafe { core::mem::zeroed() };
            binding.bias = (format % 11 + 1) as u16;
            binding.count = (format % 8) as u16;
            let mut table = [u32::MAX; 32];
            let start = binding.bias as usize + 1;
            let generation = AtomicU64::new(format as u64);
            r.rows = token(format + 1);
            r.rows_of = token(format + 2);
            r.rows_gen = format as u64;
            r.class = (format % 4) as u8;
            r.biased = 1;
            r.lead = format as u32;
            r.width = 65535 - r.lead;
            assert!(r.current_rows(r.rows_of, r.class, true, &generation));
            assert!(!r.current_rows(r.rows_of, r.class, false, &generation));
            assert!(!r.current_rows(r.rows, r.class, true, &generation));
            assert!(!r.current_rows(r.rows_of, r.class ^ 1, true, &generation));
            generation.fetch_add(1, Release);
            assert!(!r.current_rows(r.rows_of, r.class, true, &generation));
            unsafe { binding.publish(binding.bias_at(table.as_mut_ptr(), 2), r.lead, r.width) };
            assert_eq!(table[start], r.lead);
            assert_eq!(table[start + binding.count.max(1) as usize], r.width);
            assert_eq!(table.iter().filter(|&&x| x != u32::MAX).count(), 2);
            let mut shape = Shape {
                width: 16384,
                height: 73,
                pitch: 65536,
            };
            let len = format * 21233;
            let valid = shape.fit(len, 512);
            let complete = (len.saturating_sub(512) / 65536).min(73);
            assert_eq!(valid, complete > 0);
            if valid {
                assert_eq!(shape.height as usize, complete);
            }
        }
    }

    #[test]
    fn row_table_uses_all_four_discriminants() {
        for i in 1..=512usize {
            let row = Row {
                source: token(i << 4),
                offset: (i as u64).wrapping_mul(0xfedcba987654321),
                elements: i as u64 * 4093,
                format: i & 0xff,
                rid: 31,
                view: token(i + 1),
            };
            let hash = i as u64
                ^ row.offset.wrapping_mul(0x9e3779b97f4a7c15)
                ^ (row.elements * 31)
                ^ row.format as u64;
            assert_eq!(row.index(), (hash >> 7) as usize % 1024);
            assert!(row.matches(&row));
            assert!(!row.matches(&Row {
                source: token(i << 5),
                ..row
            }));
            assert!(!row.matches(&Row {
                offset: row.offset ^ 1,
                ..row
            }));
            assert!(!row.matches(&Row {
                format: row.format ^ 1,
                ..row
            }));
            assert!(!row.matches(&Row {
                elements: row.elements + 1,
                ..row
            }));
        }
    }

    #[test]
    fn indirect_resolution_uses_budget_only_in_auto_mode() {
        for gb in 0u64..=256 {
            for adjustment in [-1i64, 0, 1] {
                let size = (gb << 30).saturating_add_signed(adjustment);
                assert_eq!(
                    resolve_indirect(-1, size),
                    (1..6 * 1024 * 1024 * 1024).contains(&size)
                );
                assert!(resolve_indirect(1, size));
                assert!(!resolve_indirect(0, size));
            }
        }
    }
}
