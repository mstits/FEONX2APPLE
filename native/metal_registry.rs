// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//
// Descriptor indices belong to the renderer. Registration and the mutable
// parts of submission hold g_rmu. The submit thread alone advances log
// cursors. Keep the lists in malloc storage for nvn_teardown.inc.
use crate::metal_helpers::{Map, nvn_hm_del, nvn_hm_get, nvn_hm_put};
use core::{
    ffi::c_void,
    mem::{MaybeUninit, offset_of, size_of},
    ptr::{self, null_mut},
    slice,
    sync::atomic::{
        AtomicI32, AtomicU64, AtomicUsize,
        Ordering::{Acquire, Relaxed, Release, SeqCst},
        fence,
    },
};

type Object = *mut c_void;
type Span = [u64; 2];
const CELL_SHIFT: usize = 18;
const CELLS: u8 = 1;
const UNTRACKED: u8 = 2;
const LARGE: u8 = 3;
const BUFFER: u32 = 10;
const LINEAR: u32 = 80;
const STAND_WAIT: u8 = 2;

// Only fields used by the CPU registry are exposed. In particular Rust never
// takes ownership of an Objective-C view or reads padding in a descriptor.
#[repr(C)]
struct Texture {
    ok: i32,
    packaged: i32,
    view: Object,
    family: Object,
    span: *const c_void,
    view_info: [MaybeUninit<u8>; 16],
    view_serial: u64,
    metadata: [MaybeUninit<u8>; 20],
    used: u32,
    view_types: [MaybeUninit<u8>; 8],
    desc: Descriptor,
    view_desc: View,
    has_view: i32,
    view_data: [MaybeUninit<u8>; 20],
    stamp: u64,
    alternates: [MaybeUninit<u8>; 224],
    prev: i32,
    next: i32,
    pool_prev: i32,
    pool_next: i32,
    retired: i32,
    gone: i32,
    transient_sub: u64,
    tt1: u8,
    sparse: u8,
    evicted: u8,
    transient: u8,
    in_pool: u8,
    stand: [MaybeUninit<u8>; 27],
    frame: u64,
    stand_type: u8,
    stand_no: u8,
    mode: u8,
    pos: u32,
    aux: u32,
    lo: usize,
    hi: usize,
    used_sub: u64,
}

#[repr(C)]
struct Descriptor {
    magic: u32,
    target: u32,
    format: u32,
    flags: u32,
    layout: [MaybeUninit<u8>; 32],
    size: usize,
    layers: [MaybeUninit<u8>; 32],
    mem: usize,
    pool: *const c_void,
    offset: i64,
    tile: [MaybeUninit<u8>; 8],
    serial: u64,
}
type View = [u8; 16];
#[repr(C)]
struct Cell {
    ids: *mut i32,
    len: u32,
    cap: u32,
}
const _: () = {
    assert!(size_of::<Descriptor>() == 128 && offset_of!(Texture, desc) == 88);
    assert!(offset_of!(Texture, used) == 76 && offset_of!(Texture, frame) == 552);
    assert!(size_of::<Texture>() == 600 && size_of::<Cell>() == 16);
    assert!(offset_of!(Texture, desc.target) == 92 && offset_of!(Texture, desc.flags) == 100);
    assert!(offset_of!(Texture, desc.size) == 136 && offset_of!(Texture, desc.mem) == 176);
    assert!(offset_of!(Texture, desc.pool) == 184 && offset_of!(Texture, desc.serial) == 208);
    assert!(offset_of!(Texture, stamp) == 256 && offset_of!(Texture, gone) == 508);
    assert!(offset_of!(Texture, sparse) == 521 && offset_of!(Texture, stand_no) == 561);
    assert!(offset_of!(Texture, mode) == 562 && offset_of!(Texture, pos) == 564);
    assert!(offset_of!(Texture, aux) == 568 && offset_of!(Texture, lo) == 576);
};
#[repr(C)]
struct Ids {
    ids: *mut *mut i32,
    len: *mut usize,
    cap: *mut usize,
}
#[repr(C)]
struct Registry {
    lock: *mut u32,
    textures: *mut *mut Texture,
    all: Ids,
    untracked: Ids,
    large: Ids,
    sparse: Ids,
    live: *const AtomicUsize,
    untracked_live: *const AtomicUsize,
    cells: *mut Map,
    run_gen: *const AtomicU64,
    mapping: *mut u64,
    runs: *mut u64,
    shadow: *mut u64,
    pages: *mut u64,
    writes: *mut u64,
    overflow: *mut u64,
    map_buf: *mut *mut Span,
    run_buf: *mut *mut Span,
    shadow_buf: *mut *mut Span,
    serials: *mut *mut u64,
    capacity: *mut usize,
    drop_buffers: unsafe extern "C" fn(*const *const c_void, i32),
    serial_index: *mut Map,
    pool_index: *mut Map,
    serial_lock: *mut u32,
}
unsafe extern "C" {
    static feo_texture_registry: Registry;
    fn os_unfair_lock_lock(lock: *mut u32);
    fn os_unfair_lock_unlock(lock: *mut u32);
    fn realloc(p: Object, n: usize) -> Object;
    fn free(p: Object);
    fn getpagesize() -> i32;
    fn nvn_sparse_pool(pool: *const c_void) -> i32;
    fn own_note(serial: u64);
    fn nvn_dirty_now() -> u64;
    fn nvn_dirty_log_now() -> u64;
    fn nvn_dirty_log_take(cursor: *mut u64, pages: *mut usize, max: usize) -> i32;
    fn nvn_dirty_add_take(cursor: *mut u64, ranges: *mut [usize; 2], max: usize) -> i32;
    fn nvn_dirty_since_span(span: *const c_void, addr: usize, len: usize, stamp: u64) -> i32;
    fn nvn_dirty_sparse_writes() -> u64;
    fn nvn_sparse_gen() -> u64;
    fn nvn_sparse_shadow_gen() -> u64;
    fn nvn_dirty_sparse_log_now() -> u64;
    fn nvn_sparse_notes(cursor: *mut u64, buf: *mut Span, max: i32) -> i32;
    fn nvn_sparse_shadow_notes(cursor: *mut u64, buf: *mut Span, max: i32) -> i32;
    fn prun_notes_take(
        cursor: *mut u64,
        buf: *mut Span,
        objects: *mut *const c_void,
        n: *mut i32,
        max: i32,
    ) -> i32;
    fn nvn_dirty_sparse_log_take(cursor: *mut u64, pages: *mut usize, max: usize) -> i32;
    fn sp_dedup_blks(pages: *const usize, n: i32, blocks: *mut u64) -> i32;
    fn feo_registry_physical(r: *const Texture, npg: i32, blocks: *const u64, nblocks: i32) -> i32;
}

#[inline]
fn registry() -> &'static Registry {
    unsafe { &feo_texture_registry }
}
unsafe fn grow<T>(p: *mut T, n: usize) -> *mut T {
    let Some(bytes) = n.checked_mul(size_of::<T>()) else {
        std::process::abort()
    };
    let result = unsafe { realloc(p.cast(), bytes) }.cast::<T>();
    if result.is_null() {
        std::process::abort()
    }
    result
}

impl Texture {
    #[inline]
    fn sampled(&self) -> bool {
        self.ok != 0
            && self.gone == 0
            && !self.view.is_null()
            && self.packaged != 0
            && self.desc.serial != 0
            && (self.desc.pool.is_null() || unsafe { nvn_sparse_pool(self.desc.pool) } == 0)
    }
    #[inline]
    fn dirty(&self) -> bool {
        self.span.is_null()
            || unsafe { nvn_dirty_since_span(self.span, self.desc.mem, self.desc.size, self.stamp) }
                != 0
    }
}

impl Ids {
    unsafe fn push(&self, id: i32, initial: usize) -> u32 {
        unsafe {
            let pos = *self.len;
            if pos == *self.cap {
                *self.cap = if pos == 0 { initial } else { pos * 2 };
                *self.ids = grow(*self.ids, *self.cap);
            }
            (*self.ids).add(pos).write(id);
            *self.len += 1;
            pos as u32
        }
    }
    // Swap removal updates the displaced ID's reverse position, including
    // when the all-IDs and auxiliary lists have different tails.
    unsafe fn remove(&self, id: i32, pos: u32, aux: bool) {
        unsafe {
            let i = pos as usize;
            let ids = *self.ids;
            if i >= *self.len || *ids.add(i) != id {
                return;
            }
            *self.len -= 1;
            if i < *self.len {
                let last = *ids.add(*self.len);
                *ids.add(i) = last;
                let t = texture(last);
                if aux { (*t).aux = pos } else { (*t).pos = pos }
            }
        }
    }
}
#[inline]
unsafe fn texture(id: i32) -> *mut Texture {
    unsafe { (*registry().textures).add(id as usize) }
}
#[inline]
unsafe fn publish() {
    let s = registry();
    unsafe {
        (*s.live).store(*s.all.len, Release);
        (*s.untracked_live).store(*s.untracked.len, Release);
    }
}
#[inline]
unsafe fn bucket(key: usize) -> *mut Cell {
    unsafe { nvn_hm_get(registry().cells, (&raw const key).cast()).cast() }
}
#[inline]
unsafe fn cell_add(map: *mut Map, key: *const u8, id: i32, dedup: bool) {
    unsafe {
        let mut c = nvn_hm_get(map, key).cast::<Cell>();
        if c.is_null() {
            c = grow(null_mut(), 1);
            c.write(Cell {
                ids: null_mut(),
                len: 0,
                cap: 0,
            });
            nvn_hm_put(map, key, c.cast());
        }
        let cell = &mut *c;
        if dedup
            && cell.len != 0
            && slice::from_raw_parts(cell.ids, cell.len as usize).contains(&id)
        {
            return;
        }
        if cell.len == cell.cap {
            cell.cap = if cell.cap == 0 { 4 } else { cell.cap * 2 };
            cell.ids = grow(cell.ids, cell.cap as usize);
        }
        cell.ids.add(cell.len as usize).write(id);
        cell.len += 1;
    }
}
unsafe fn cell_del(map: *mut Map, key: *const u8, id: i32) {
    unsafe {
        let c = nvn_hm_get(map, key).cast::<Cell>();
        if c.is_null() {
            return;
        }
        let ids = slice::from_raw_parts_mut((*c).ids, (*c).len as usize);
        if let Some(i) = ids.iter().position(|&x| x == id) {
            (*c).len -= 1;
            ids[i] = ids[(*c).len as usize];
            if (*c).len == 0 {
                nvn_hm_del(map, key);
                free((*c).ids.cast());
                free(c.cast());
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn treg_sampled_pkg_del(id: i32) {
    let s = registry();
    unsafe {
        let r = texture(id);
        if (*r).mode == 0 {
            return;
        }
        s.all.remove(id, (*r).pos, false);
        match (*r).mode {
            CELLS => {
                for key in ((*r).lo >> CELL_SHIFT)..=(((*r).hi - 1) >> CELL_SHIFT) {
                    cell_del(s.cells, (&raw const key).cast(), id)
                }
            }
            UNTRACKED => s.untracked.remove(id, (*r).aux, true),
            LARGE => s.large.remove(id, (*r).aux, true),
            _ => {}
        }
        (*r).mode = 0;
        publish();
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn treg_sampled_pkg_add(id: i32) {
    let s = registry();
    unsafe {
        let r = texture(id);
        if !(*r).sampled() {
            if (*r).mode != 0 {
                treg_sampled_pkg_del(id)
            }
            return;
        }
        let lo = (*r).desc.mem;
        let hi = if lo == 0 {
            lo
        } else {
            lo.wrapping_add((*r).desc.size)
        };
        let want = if (*r).span.is_null() || hi <= lo {
            UNTRACKED
        } else if ((hi - 1) >> CELL_SHIFT) - (lo >> CELL_SHIFT) >= 64 {
            LARGE
        } else {
            CELLS
        };
        if (*r).mode != 0 {
            if want == (*r).mode && (want != CELLS || ((*r).lo == lo && (*r).hi == hi)) {
                return;
            }
            treg_sampled_pkg_del(id);
        }
        (*r).pos = s.all.push(id, 256);
        (*r).lo = lo;
        (*r).hi = hi;
        match want {
            CELLS => {
                for key in (lo >> CELL_SHIFT)..=((hi - 1) >> CELL_SHIFT) {
                    cell_add(s.cells, (&raw const key).cast(), id, false)
                }
            }
            UNTRACKED => (*r).aux = s.untracked.push(id, 32),
            _ => (*r).aux = s.large.push(id, 32),
        }
        (*r).mode = want;
        publish();
    }
}

// A stale entry swaps its replacement into the current position. For cells
// the last removal frees the bucket, so stop before reloading its length.
enum Scan<'a> {
    List(&'a Ids),
    Bucket(*mut Cell),
}
#[inline]
unsafe fn scan(source: Scan<'_>, hit: impl Fn(&Texture) -> bool) {
    unsafe {
        let mut i = 0;
        loop {
            let (ids, n) = match source {
                Scan::List(list) => (*list.ids, *list.len),
                Scan::Bucket(c) if c.is_null() => return,
                Scan::Bucket(c) => ((*c).ids, (*c).len as usize),
            };
            if i >= n {
                return;
            }
            let id = *ids.add(i);
            let t = &*texture(id);
            if !t.sampled() {
                treg_sampled_pkg_del(id);
                if n == 1 {
                    return;
                }
                continue;
            }
            if hit(t) {
                own_note(t.desc.serial)
            }
            i += 1;
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn treg_sampled_pkg_notes(force: i32) {
    // Single submit thread, independent of descriptor and pool lifetime.
    static mut CHECKED: u64 = 0;
    static mut LOG: u64 = 0;
    static mut ADD: u64 = 0;
    let s = registry();
    unsafe {
        if (*s.live).load(Acquire) == 0 {
            return;
        }
        let dirty = nvn_dirty_now();
        if force == 0 && CHECKED == dirty && nvn_dirty_log_now() == LOG {
            return;
        }
        CHECKED = dirty;
        let mut pages = [0; 512];
        let mut ranges = [[0; 2]; 64];
        let np = nvn_dirty_log_take(&raw mut LOG, pages.as_mut_ptr(), pages.len());
        let nr = nvn_dirty_add_take(&raw mut ADD, ranges.as_mut_ptr(), ranges.len());
        let full = force != 0 || np < 0 || nr < 0;
        if !full && np == 0 && nr == 0 && (*s.untracked_live).load(Acquire) == 0 {
            return;
        }
        os_unfair_lock_lock(s.lock);
        if full {
            scan(Scan::List(&s.all), Texture::dirty);
        } else {
            scan(Scan::List(&s.untracked), |_| true);
            if np > 0 {
                let pages = &mut pages[..np as usize];
                pages.sort_unstable();
                let mut unique = 0;
                for i in 0..pages.len() {
                    if unique == 0 || pages[i] != pages[unique - 1] {
                        pages[unique] = pages[i];
                        unique += 1;
                    }
                }
                let page_size = getpagesize() as usize;
                let pages = &pages[..unique];
                scan(Scan::List(&s.large), |t| {
                    let i = pages.partition_point(|p| p.wrapping_add(page_size) <= t.desc.mem);
                    i < pages.len() && pages[i] < t.desc.mem.wrapping_add(t.desc.size) && t.dirty()
                });
                for group in pages.chunk_by(|x, y| x >> CELL_SHIFT == y >> CELL_SHIFT) {
                    let c = bucket(group[0] >> CELL_SHIFT);
                    scan(Scan::Bucket(c), |t| {
                        let hi = t.desc.mem.wrapping_add(t.desc.size);
                        group
                            .iter()
                            .any(|&p| p < hi && p.wrapping_add(page_size) > t.desc.mem)
                            && t.dirty()
                    });
                }
            }
            for &[lo, hi] in &ranges[..nr as usize] {
                if hi <= lo {
                    continue;
                }
                let start = lo >> CELL_SHIFT;
                let end = (hi - 1) >> CELL_SHIFT;
                let hit = |t: &Texture| t.lo < hi && t.hi > lo && t.dirty();
                if end - start >= 256 {
                    scan(Scan::List(&s.all), hit);
                } else {
                    scan(Scan::List(&s.large), hit);
                    for key in start..=end {
                        scan(Scan::Bucket(bucket(key)), hit)
                    }
                }
            }
        }
        os_unfair_lock_unlock(s.lock);
    }
}

// A negative count signals overflow. Join sorted intervals once per log
// so each sparse registration needs at most one binary search per log.
struct Notes<'a> {
    spans: &'a [Span],
    count: i32,
}
impl Notes<'_> {
    fn overlaps(&self, lo: u64, hi: u64) -> bool {
        if self.count < 0 {
            return true;
        }
        let i = self.spans.partition_point(|span| span[1] <= lo);
        i < self.spans.len() && self.spans[i][0] < hi
    }
}

unsafe fn take_notes<'a>(
    slot: &'a mut *mut Span,
    cap: i32,
    read: impl FnOnce(*mut Span, i32) -> i32,
) -> Notes<'a> {
    unsafe {
        if slot.is_null() {
            *slot = grow(null_mut(), cap as usize)
        }
        let n = read(*slot, cap);
        let ranges = slice::from_raw_parts_mut(*slot, n.max(0) as usize);
        ranges.sort_unstable_by_key(|x| x[0]);
        let mut w = 0;
        for i in 0..ranges.len() {
            let range = ranges[i];
            if w > 0 && range[0] <= ranges[w - 1][1] {
                ranges[w - 1][1] = ranges[w - 1][1].max(range[1]);
            } else {
                ranges[w] = range;
                w += 1;
            }
        }
        Notes {
            spans: &ranges[..w],
            count: n,
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn treg_sparse_notes() {
    const RUNS: usize = 1024;
    const NOTES: i32 = 4096;
    // Reused only by the submit thread. The buffer pointers themselves are
    // compared for identity and do not own references to the buffers.
    static mut BUFFERS: [*const c_void; RUNS] = [ptr::null(); RUNS];
    let s = registry();
    unsafe {
        // Snapshot writes first. The write counter can be published after
        // its dirty-page record and must never mask a concurrent write.
        let writes = nvn_dirty_sparse_writes();
        let map = nvn_sparse_gen() != *s.mapping;
        let run = (*s.run_gen).load(Acquire) != *s.runs;
        let shadow = nvn_sparse_shadow_gen() != *s.shadow || writes != *s.writes;
        let physical = nvn_dirty_sparse_log_now() != *s.pages || writes != *s.writes;
        if !map && !run && !shadow && !physical {
            return;
        }

        let ranges = take_notes(&mut *s.map_buf, NOTES, |buf, n| {
            if map {
                nvn_sparse_notes(s.mapping, buf, n)
            } else {
                0
            }
        });
        let mut nb = 0;
        let buffers = (&raw mut BUFFERS).cast();
        let runs = take_notes(&mut *s.run_buf, RUNS as i32, |buf, n| {
            if run {
                prun_notes_take(s.runs, buf, buffers, &mut nb, n)
            } else {
                0
            }
        });
        let shadows = take_notes(&mut *s.shadow_buf, NOTES, |buf, n| {
            if shadow {
                nvn_sparse_shadow_notes(s.shadow, buf, n)
            } else {
                0
            }
        });
        let mut pages = [0; 512];
        let mut blocks = [0; 512];
        let np = if physical {
            nvn_dirty_sparse_log_take(s.pages, pages.as_mut_ptr(), pages.len())
        } else {
            0
        };
        let nblocks = if np > 0 {
            sp_dedup_blks(pages.as_ptr(), np, blocks.as_mut_ptr())
        } else {
            0
        };
        if [ranges.count, runs.count, shadows.count, np]
            .iter()
            .any(|&n| n < 0)
        {
            *s.overflow = (*s.overflow).wrapping_add(1);
        }
        if ranges.count == 0 && runs.count == 0 && shadows.count == 0 && np == 0 {
            *s.writes = writes;
            return;
        }
        let mut ns = 0;
        let mut kept = 0;
        os_unfair_lock_lock(s.lock);
        if runs.count != 0 {
            (s.drop_buffers)(buffers, nb)
        }
        let ids = *s.sparse.ids;
        for i in 0..*s.sparse.len {
            let id = *ids.add(i);
            let t = &mut *texture(id);
            // Finalized pools must never be followed.
            if t.ok == 0
                || t.gone != 0
                || t.desc.pool.is_null()
                || nvn_sparse_pool(t.desc.pool) == 0
            {
                t.sparse = 0;
                continue;
            }
            *ids.add(kept) = id;
            kept += 1;
            let lo = t.desc.mem as u64;
            let hi = t.desc.mem.wrapping_add(t.desc.size) as u64;
            let buffer = t.desc.target == BUFFER;
            if ranges.overlaps(lo, hi)
                || ((buffer || t.desc.flags & LINEAR != 0) && runs.overlaps(lo, hi))
            {
                if t.stand_no == STAND_WAIT {
                    t.stand_no = 0
                }
            } else if t.view.is_null()
                || (!buffer && t.packaged == 0)
                || (!shadows.overlaps(lo, hi)
                    && (np == 0 || feo_registry_physical(t, np, blocks.as_ptr(), nblocks) == 0))
            {
                continue;
            }
            if t.desc.serial == 0 {
                continue;
            }
            if ns == *s.capacity {
                *s.capacity = if ns == 0 { 64 } else { ns * 2 };
                *s.serials = grow(*s.serials, *s.capacity);
            }
            (*s.serials).add(ns).write(t.desc.serial);
            ns += 1;
        }
        *s.sparse.len = kept;
        os_unfair_lock_unlock(s.lock);
        if ns != 0 {
            let serials = slice::from_raw_parts_mut(*s.serials, ns);
            serials.sort_unstable();
            for i in 0..ns {
                if i == 0 || serials[i] != serials[i - 1] {
                    own_note(serials[i])
                }
            }
        }
        *s.writes = writes;
    }
}

// Cached objects stay with the Objective-C renderer. Callbacks can remove a
// sampled entry, so never hold a Rust borrow of a texture over drop_views.
type IndexFn = unsafe extern "C" fn(i32, *const Descriptor, i32);
#[repr(C)]
struct Lifetime {
    count: *mut i32,
    occupied: *mut *mut u64,
    words: *mut i32,
    transient: Ids,
    transient_gen: *mut u64,
    any: *mut i32,
    retired_used: *mut u64,
    submission: *mut u64,
    epoch: *mut u64,
    synced: *mut u64,
    serials: *const AtomicU64,
    locations: *const AtomicU64,
    feedback: *const AtomicU64,
    frame: *const AtomicU64,
    rectangle: *const AtomicI32,
    shape: *mut Map,
    shape_wants: unsafe extern "C" fn(*const Descriptor) -> i32,
    pair: IndexFn,
    alias: IndexFn,
    bump: unsafe extern "C" fn(i32, i32),
    clear: unsafe extern "C" fn(i32),
    retype: unsafe extern "C" fn(i32),
    drop_views: unsafe extern "C" fn(*mut Texture),
    drop_stand: unsafe extern "C" fn(*mut Texture),
    shared: unsafe extern "C" fn(*const Descriptor) -> i32,
    target: unsafe extern "C" fn(*const Descriptor, *const View) -> i32,
    location: unsafe extern "C" fn(*const Descriptor) -> u64,
}
unsafe extern "C" {
    static feo_lifetime: Lifetime;
    static g_ser_gen: AtomicU64;
    fn own_peek_ref(serial: u64) -> *const c_void;
    fn own_tex_live(serial: u64) -> i32;
    fn own_ghost_any() -> i32;
    fn own_ghost_touch_batch(serials: *const u64, n: usize);
    fn own_note_info_at(g: u64, serial: *mut u64, flags: *mut u8) -> i32;
    fn memcmp(a: *const c_void, b: *const c_void, len: usize) -> i32;
}
#[inline]
fn lifetime() -> &'static Lifetime {
    unsafe { &feo_lifetime }
}

unsafe fn serial_walk(serial: u64, mut visit: impl FnMut(i32, *mut Texture)) -> bool {
    unsafe {
        let head = nvn_hm_get(registry().serial_index, (&raw const serial).cast()) as usize as i32;
        let mut k = head;
        while k != 0 {
            let r = texture(k - 1);
            visit(k - 1, r);
            k = (*r).next;
        }
        head != 0
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn treg_retire_serial(serial: u64) {
    let s = registry();
    unsafe {
        os_unfair_lock_lock(s.lock);
        if serial_walk(serial, |_, r| {
            (*r).retired = 1;
            (lifetime().drop_views)(r);
        }) {
            own_note(serial)
        }
        os_unfair_lock_unlock(s.lock);
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn treg_drop_serial_views(serials: *const u64, n: u32) {
    if serials.is_null() || n == 0 {
        return;
    }
    let s = registry();
    unsafe {
        os_unfair_lock_lock(s.lock);
        for &serial in slice::from_raw_parts(serials, n as usize) {
            serial_walk(serial, |_, r| (lifetime().drop_views)(r));
        }
        os_unfair_lock_unlock(s.lock);
    }
}

unsafe fn drop_transients(force: bool) {
    let l = lifetime();
    unsafe {
        let mut w = 0;
        let mut dropped = false;
        let ids = *l.transient.ids;
        for i in 0..*l.transient.len {
            let id = *ids.add(i);
            let r = texture(id);
            if (*r).ok != 0 && (*r).retired != 0 && !(*r).view.is_null() {
                let sub = (*r).transient_sub;
                if !force && (sub == 0 || sub != *l.submission) {
                    *ids.add(w) = id;
                    w += 1;
                    continue;
                }
                if sub == 0 {
                    dropped = true;
                    let t = &(*r).desc;
                    if t.serial != 0
                        && own_peek_ref(t.serial).is_null()
                        && !(t.target == BUFFER && (l.shared)(t) != 0)
                    {
                        (*r).evicted = 1;
                        (l.clear)(id);
                    }
                }
                (l.drop_views)(r);
            }
            (*r).transient = 0;
            (*r).transient_sub = 0;
        }
        *l.transient.len = w;
        if force && dropped {
            *l.transient_gen = (*l.transient_gen).wrapping_add(1)
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn ser_sync() {
    const LOG: u64 = 32768;
    const GHOST_EVICT: u8 = 1;
    let l = lifetime();
    unsafe {
        let end = g_ser_gen.load(SeqCst);
        let delta = end.wrapping_sub(*l.synced);
        let mut ok = delta <= LOG;
        if ok {
            for i in 1..=delta {
                let mut serial = 0;
                let mut flags = 0;
                if own_note_info_at((*l.synced).wrapping_add(i), &mut serial, &mut flags) == 0 {
                    ok = false;
                    break;
                }
                if serial == 0 {
                    continue;
                }
                let ghost = flags & GHOST_EVICT != 0;
                let mut evicted = None;
                serial_walk(serial, |id, r| {
                    (*r).view_serial = 0;
                    if (*r).retired == 0 || ((*r).view.is_null() && !ghost) {
                        return;
                    }
                    if !*evicted.get_or_insert_with(|| own_peek_ref(serial).is_null()) {
                        return;
                    }
                    if !(*r).view.is_null() {
                        (l.drop_views)(r);
                        (*r).transient_sub = 0;
                    }
                    if ghost && !((*r).desc.target == BUFFER && (l.shared)(&(*r).desc) != 0) {
                        (*r).evicted = 1;
                        (l.clear)(id);
                    }
                });
            }
        }
        if !ok {
            *l.epoch = (*l.epoch).wrapping_add(1);
            drop_transients(true);
        }
        *l.synced = end;
    }
}

// Retiring a few views should not allocate. Larger batches spill once and
// can grow without touching the renderer's teardown-owned storage.
struct Batch<T: Copy> {
    inline: [T; 64],
    len: usize,
    heap: Vec<T>,
}
impl<T: Copy> Batch<T> {
    fn new(empty: T) -> Self {
        Self {
            inline: [empty; 64],
            len: 0,
            heap: Vec::new(),
        }
    }
    fn try_push(&mut self, value: T) -> bool {
        if self.len < 64 {
            self.inline[self.len] = value;
        } else {
            if self.len == 64 {
                if self.heap.try_reserve(128).is_err() {
                    return false;
                }
                self.heap.extend_from_slice(&self.inline);
            }
            if self.heap.try_reserve(1).is_err() {
                return false;
            }
            self.heap.push(value);
        }
        self.len += 1;
        true
    }
    fn push(&mut self, value: T) {
        if !self.try_push(value) {
            std::process::abort()
        }
    }
    fn slice(&self) -> &[T] {
        if self.len <= 64 {
            &self.inline[..self.len]
        } else {
            &self.heap
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn treg_ghost_touch_sub() {
    let l = lifetime();
    let s = registry();
    unsafe {
        if *l.retired_used != *l.submission || own_ghost_any() == 0 {
            return;
        }
        let mut batch = Batch::new(0);
        os_unfair_lock_lock(s.lock);
        for i in 0..*l.transient.len {
            let r = &*texture(*(*l.transient.ids).add(i));
            if r.ok != 0
                && r.retired != 0
                && r.desc.serial != 0
                && r.used_sub == *l.submission
                && !batch.try_push(r.desc.serial)
            {
                break;
            }
        }
        os_unfair_lock_unlock(s.lock);
        if batch.len != 0 {
            own_ghost_touch_batch(batch.slice().as_ptr(), batch.len)
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn treg_finish_submission() {
    let l = lifetime();
    let s = registry();
    unsafe {
        if *l.any == 0 && g_ser_gen.load(Relaxed) == *l.synced {
            return;
        }
        os_unfair_lock_lock(s.lock);
        if g_ser_gen.load(SeqCst) != *l.synced {
            ser_sync()
        }
        if *l.any != 0 {
            drop_transients(false)
        }
        *l.any = 0;
        os_unfair_lock_unlock(s.lock);
    }
}

// The pool and serial indices hold 1-based IDs so NULL is always the end
// of a chain. Only serial-head updates also exclude serial-only readers.
unsafe fn unlink(id: i32) {
    let s = registry();
    unsafe {
        let r = &mut *texture(id);
        if r.ok != 0 && r.desc.serial != 0 {
            if r.prev != 0 {
                (*texture(r.prev - 1)).next = r.next;
            } else {
                let key = (&raw const r.desc.serial).cast();
                os_unfair_lock_lock(s.serial_lock);
                if r.next != 0 {
                    nvn_hm_put(s.serial_index, key, r.next as usize as Object);
                } else {
                    nvn_hm_del(s.serial_index, key);
                }
                os_unfair_lock_unlock(s.serial_lock);
            }
            if r.next != 0 {
                (*texture(r.next - 1)).prev = r.prev
            }
            r.prev = 0;
            r.next = 0;
        }
        if r.in_pool != 0 {
            let key = (&raw const r.desc.pool).cast();
            if r.pool_prev != 0 {
                (*texture(r.pool_prev - 1)).pool_next = r.pool_next
            } else if r.pool_next != 0 {
                nvn_hm_put(s.pool_index, key, r.pool_next as usize as Object);
            } else {
                nvn_hm_del(s.pool_index, key);
            }
            if r.pool_next != 0 {
                (*texture(r.pool_next - 1)).pool_prev = r.pool_prev
            }
            r.pool_prev = 0;
            r.pool_next = 0;
            r.in_pool = 0;
        }
    }
}
unsafe fn link_pool(id: i32) {
    let s = registry();
    unsafe {
        let r = &mut *texture(id);
        if r.ok == 0 || r.gone != 0 || r.desc.pool.is_null() || r.in_pool != 0 {
            return;
        }
        let key = (&raw const r.desc.pool).cast();
        // Insertion returns the old chain head. Pool readers share g_rmu.
        let head = nvn_hm_put(s.pool_index, key, (id + 1) as usize as Object) as usize as i32;
        r.pool_prev = 0;
        r.pool_next = head;
        if head != 0 {
            (*texture(head - 1)).pool_prev = id + 1
        }
        r.in_pool = 1;
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn imshape_treg_idx(id: i32, t: *const Descriptor, add: i32) {
    let l = lifetime();
    unsafe {
        if id < 0 || (l.shape_wants)(t) == 0 {
            return;
        }
        let k = [(*t).pool as u64, (*t).offset as u64];
        let key = k.as_ptr().cast();
        if add != 0 {
            cell_add(l.shape, key, id, true)
        } else {
            cell_del(l.shape, key, id)
        }
    }
}
unsafe fn indices(id: i32, t: *const Descriptor, add: i32) {
    let l = lifetime();
    unsafe {
        (l.pair)(id, t, add);
        (l.alias)(id, t, add);
        imshape_treg_idx(id, t, add);
    }
}
unsafe fn gone(id: i32) {
    let l = lifetime();
    unsafe {
        let r = texture(id);
        if (*r).gone == 0 {
            (l.bump)(id, 0);
            indices(id, &(*r).desc, 0);
            (*r).gone = 1;
            (*l.feedback).fetch_add(1, Release);
        }
        (l.drop_views)(r);
        (l.drop_stand)(r);
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_reg_tex_gone(id: i32) {
    let s = registry();
    unsafe {
        os_unfair_lock_lock(s.lock);
        if id >= 0 && id < *lifetime().count && (*texture(id)).ok != 0 {
            gone(id)
        }
        os_unfair_lock_unlock(s.lock);
    }
}

// Objective-C retains its stack block and invokes it synchronously under
// the registration lock after all descriptors have been marked gone.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_treg_finalize_locked(
    pool: *const c_void,
    block: *const c_void,
    notify: unsafe extern "C" fn(*const c_void, *const u64, usize),
) {
    unsafe {
        let mut batch = Batch::new(0);
        let mut k = nvn_hm_del(registry().pool_index, (&raw const pool).cast()) as usize as i32;
        while k != 0 {
            let id = k - 1;
            let r = &mut *texture(id);
            k = r.pool_next;
            r.pool_prev = 0;
            r.pool_next = 0;
            r.in_pool = 0;
            if r.ok == 0 || r.desc.pool != pool {
                continue;
            }
            if r.desc.serial != 0 {
                batch.push(r.desc.serial)
            }
            gone(id);
        }
        if !block.is_null() {
            notify(block, batch.slice().as_ptr(), batch.len)
        }
    }
}
unsafe fn extend_zeroed<T>(slot: *mut *mut T, start: usize, end: usize) {
    unsafe {
        *slot = grow(*slot, end);
        (*slot).add(start).write_bytes(0, end - start);
    }
}
unsafe fn extend_occupied(slot: *mut *mut u64, words: *mut i32, n: usize) {
    unsafe {
        let count = n.div_ceil(64);
        if (*words as usize) < count {
            extend_zeroed(slot, *words as usize, count);
            *words = count as i32;
        }
    }
}
unsafe fn mark(bitmap: *mut u64, id: usize, enabled: bool) {
    unsafe {
        let word = &mut *bitmap.add(id >> 6);
        let bit = 1u64 << (id & 63);
        if enabled { *word |= bit } else { *word &= !bit }
    }
}
unsafe fn equal<T>(a: *const T, b: *const T) -> bool {
    unsafe { memcmp(a.cast(), b.cast(), size_of::<T>()) == 0 }
}

unsafe fn register(id: i32, t: *const Descriptor, v: *const View, bump: bool) -> i32 {
    const RECTANGLE: i32 = 7;
    let s = registry();
    let l = lifetime();
    unsafe {
        let live = !t.is_null();
        if id < 0 || (!live && (id >= *l.count || (*texture(id)).ok == 0)) {
            return -1;
        }
        if id >= *l.count {
            let Some(end) = id.checked_add(1024) else {
                std::process::abort()
            };
            extend_zeroed(s.textures, *l.count as usize, end as usize);
            extend_occupied(l.occupied, l.words, end as usize);
            *l.count = end;
        }
        let r = texture(id);
        let has_view = i32::from(!v.is_null());
        let same = live
            && (*r).ok != 0
            && (*r).has_view == has_view
            && equal(&(*r).desc, t)
            && (v.is_null() || equal(&(*r).view_desc, v));
        let revive = (*r).gone != 0;
        if revive {
            (*r).gone = 0;
            (l.bump)(id, 0);
            if (*r).ok != 0 {
                indices(id, &(*r).desc, 1);
                if same {
                    link_pool(id)
                }
            }
        }
        if !same {
            (l.bump)(id, 0);
            // Preserve the ID's general read history on replacement. Only
            // the typed marks belong to the previous texture type.
            let target = if live { (l.target)(t, v) } else { -1 };
            if !live || (*r).ok == 0 {
                (l.clear)(id)
            } else {
                let old_view = if (*r).has_view != 0 {
                    &raw const (*r).view_desc
                } else {
                    ptr::null()
                };
                if (l.target)(&(*r).desc, old_view) != target {
                    (l.retype)(id)
                }
            }
            unlink(id);
            (l.drop_views)(r);
            (l.drop_stand)(r);
            (*r).tt1 = 0;
            (*r).frame = (*l.frame).load(SeqCst);
            if (*r).ok != 0 {
                indices(id, &(*r).desc, 0)
            }
            (*r).ok = i32::from(live);
            mark(*l.occupied, id as usize, live);
            if live {
                ptr::copy(t, &raw mut (*r).desc, 1)
            }
            (*r).has_view = has_view;
            if !v.is_null() {
                ptr::copy(v, &raw mut (*r).view_desc, 1)
            }
            if live {
                link_pool(id);
                if target == RECTANGLE {
                    (*l.rectangle).store(1, Relaxed)
                }
                indices(id, t, 1);
            }
            (*r).retired = 0;
            (*r).transient_sub = 0;
            (*r).evicted = 0;
            (*r).used = 0;
            (*r).used_sub = 0;
            if live && (*t).serial != 0 {
                (*r).retired = i32::from(own_tex_live((*t).serial) == 0);
                let key = (&raw const (*t).serial).cast();
                // Publish both links before any serial-only reader can see the new head.
                os_unfair_lock_lock(s.serial_lock);
                let head =
                    nvn_hm_put(s.serial_index, key, (id + 1) as usize as Object) as usize as i32;
                (*r).next = head;
                if head != 0 {
                    (*texture(head - 1)).prev = id + 1
                }
                os_unfair_lock_unlock(s.serial_lock);
            }
        }
        if (!same || revive)
            && live
            && (*r).sparse == 0
            && !(*t).pool.is_null()
            && nvn_sparse_pool((*t).pool) != 0
        {
            s.sparse.push(id, 256);
            (*r).sparse = 1;
        }
        if !same && id < (1 << 20) {
            (*l.locations.add(id as usize)).store((l.location)(t), Release);
            (*l.serials.add(id as usize)).store(if live { (*t).serial } else { 0 }, Release);
        }
        if bump && (!same || revive) {
            (*l.feedback).fetch_add(1, Release);
        }
        i32::from(same)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn reg_tex_locked(id: i32, t: *const Descriptor, v: *const View) -> i32 {
    unsafe { register(id, t, v, true) }
}

// Clamp the signed interval before indexing. Visit live bits in ascending
// order, preserving the renderer's generation log order and release order.
unsafe fn walk_occupied(
    bitmap: *mut u64,
    lo: usize,
    hi: usize,
    clear: bool,
    mut f: impl FnMut(i32),
) {
    if hi <= lo {
        return;
    }
    let first = lo >> 6;
    let last = (hi - 1) >> 6;
    unsafe {
        for i in first..=last {
            let slot = bitmap.add(i);
            let mut bits = *slot;
            if i == first {
                bits &= u64::MAX << (lo & 63)
            }
            if i == last && hi & 63 != 0 {
                bits &= (1 << (hi & 63)) - 1
            }
            if clear {
                *slot &= !bits
            }
            while bits != 0 {
                let bit = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                f(((i << 6) + bit) as i32);
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_treg_unreg_range(base: i32, count: i32, want: i32) -> i32 {
    let lo = base.max(0);
    let hi = base.saturating_add(count);
    if hi <= lo {
        return 0;
    }
    let s = registry();
    let l = lifetime();
    unsafe {
        os_unfair_lock_lock(s.lock);
        let mut any = false;
        let mut log = false;
        walk_occupied(
            *l.occupied,
            lo as usize,
            hi.min(*l.count) as usize,
            false,
            |id| {
                if register(id, ptr::null(), ptr::null(), false) >= 0 {
                    any = true;
                    log |= id == want;
                }
            },
        );
        if any {
            (*l.feedback).fetch_add(1, Release);
        }
        os_unfair_lock_unlock(s.lock);
        i32::from(log)
    }
}

// The six native view/ID arrays are retained by the renderer. The two
// rectangle variants can exist independently of the normalized sampler.
#[repr(C)]
struct Sampler {
    params: [u8; 8],
    lod: [f32; 4],
    border: [f32; 4],
}
#[repr(C)]
struct Variant {
    views: *mut *mut Object,
    ids: *mut *mut u64,
}
#[repr(C)]
struct Samplers {
    params: *mut *mut Sampler,
    valid: *mut *mut u8,
    occupied: *mut *mut u64,
    words: *mut i32,
    count: *mut i32,
    weights: *mut *mut [f32; 4],
    variants: [Variant; 6],
    border: *const AtomicI32,
    open: *const AtomicU64,
    committed: *const AtomicU64,
}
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
    fn feo_sampler_retire(objects: *const Object, n: usize, fence: u64, bulk: i32);
}
const _: () = assert!(size_of::<Sampler>() == 40 && offset_of!(Sampler, border) == 24);

impl Samplers {
    unsafe fn grow(&self, end: usize) {
        unsafe {
            let start = *self.count as usize;
            *self.params = grow(*self.params, end);
            extend_zeroed(self.valid, start, end);
            *self.weights = grow(*self.weights, end);
            for variant in &self.variants {
                extend_zeroed(variant.views, start, end);
                extend_zeroed(variant.ids, start, end);
            }
            extend_occupied(self.occupied, self.words, end);
            *self.count = end as i32;
        }
    }
    #[inline]
    unsafe fn detach(&self, id: usize, range: bool, rect: bool, mut save: impl FnMut(Object)) {
        unsafe {
            for (start, end) in [(0, 4), (4, 6)] {
                if range
                    && ((start == 4 && !rect) || (*(*self.variants[start].views).add(id)).is_null())
                {
                    continue;
                }
                for v in &self.variants[start..end] {
                    let view = (*v.views).add(id);
                    if !(*view).is_null() {
                        save(view.replace(null_mut()));
                        *(*v.ids).add(id) = 0;
                    }
                }
            }
        }
    }
    unsafe fn retire(&self, old: &[Object], bulk: bool) {
        if old.is_empty() {
            return;
        }
        // GPU resource IDs do not retain samplers. Snapshot the open (or
        // last committed) fence only after releasing the registry lock.
        fence(SeqCst);
        unsafe {
            let open = (*self.open).load(SeqCst);
            let wait = if open != 0 {
                open
            } else {
                (*self.committed).load(SeqCst)
            };
            feo_sampler_retire(old.as_ptr(), old.len(), wait, i32::from(bulk));
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_reg_samp(id: i32, sp: *const Sampler) {
    if id < 0 {
        return;
    }
    let lock = registry().lock;
    unsafe {
        let s = &feo_samplers;
        let i = id as usize;
        os_unfair_lock_lock(lock);
        let live = id < *s.count && *(*s.valid).add(i) != 0;
        if (!live && sp.is_null()) || (live && !sp.is_null() && equal((*s.params).add(i), sp)) {
            os_unfair_lock_unlock(lock);
            return;
        }
        if id >= *s.count {
            let Some(end) = id.checked_add(256) else {
                std::process::abort()
            };
            s.grow(end as usize);
        }
        // A single registration can retire at most its six variants.
        let mut old = [null_mut(); 6];
        let mut count = 0;
        s.detach(i, false, true, |view| {
            old[count] = view;
            count += 1;
        });
        *(*s.valid).add(i) = u8::from(!sp.is_null());
        mark(*s.occupied, i, !sp.is_null());
        if !sp.is_null() {
            ptr::copy(sp, (*s.params).add(i), 1);
            let mut nearest = 0;
            let mut twin = 0;
            let mut weights = [0.; 4];
            if nvn_border(
                (*sp).border.as_ptr(),
                (*sp).params.as_ptr().add(2),
                (*sp).params[7] as i32,
                &mut nearest,
                &mut twin,
                weights.as_mut_ptr(),
            ) != 0
            {
                (*s.border).store(1, SeqCst);
            }
        }
        (lifetime().bump)(id, 1);
        os_unfair_lock_unlock(lock);
        s.retire(&old[..count], false);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_unreg_samp_range(base: i32, count: i32) {
    let lo = base.max(0);
    let hi = base.saturating_add(count);
    if hi <= lo {
        return;
    }
    let lock = registry().lock;
    unsafe {
        let s = &feo_samplers;
        let mut old = Batch::new(null_mut());
        let rect = (*lifetime().rectangle).load(Relaxed) != 0;
        os_unfair_lock_lock(lock);
        walk_occupied(
            *s.occupied,
            lo as usize,
            hi.min(*s.count) as usize,
            true,
            |id| {
                s.detach(id as usize, true, rect, |view| old.push(view));
                *(*s.valid).add(id as usize) = 0;
                (lifetime().bump)(id, 1);
            },
        );
        os_unfair_lock_unlock(lock);
        s.retire(old.slice(), true);
    }
}
