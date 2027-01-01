// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//
// CPU-published NVN texture storage. Explicit flushes also populate the
// first-use range index. The submit path normally visits only dirty cells,
// GPU-deferred writes and repeatedly disturbed shared page edges.
use crate::layout::TexDesc;
use core::{
    ffi::{CStr, c_char, c_void},
    hash::{BuildHasherDefault, Hasher},
    mem::{MaybeUninit, offset_of},
    ptr,
    sync::atomic::{
        AtomicU64, AtomicUsize,
        Ordering::{Acquire, Relaxed, Release},
    },
};
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
};

const CELL_SHIFT: usize = 18;
const LARGE: u64 = 16 << 20;
const POLL_BYTES: u64 = 128 << 20;
const HOT_BYTES: usize = 64 << 10;
const UPLOADED: i32 = 0;
const GPU_NOW: i32 = 2;
const ZERO: i32 = 3;
const PENDING: i32 = 4;
const TARGET_BUFFER: i32 = 10;
const CPU_NO_ACCESS: u32 = 1;
const LINEAR: i32 = 0x10;
const LINEAR_RENDER_TARGET: i32 = 0x40;
const DISPLAY: i32 = 1;
const VIDEO_DECODE: i32 = 2;

// Serials and region numbers are internal integer keys. Fold the upper
// address bits into the bucket index, as in the report lookup table.
#[derive(Default)]
struct IndexHash(u64);

impl Hasher for IndexHash {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write_u64(&mut self, key: u64) {
        let value = key.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        self.0 = value ^ (value >> 32);
    }

    fn write_usize(&mut self, key: usize) {
        self.write_u64(key as u64);
    }

    fn write(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.write_u64(self.0 ^ u64::from(*byte));
        }
    }
}

type Index<K, V> = HashMap<K, V, BuildHasherDefault<IndexHash>>;

unsafe extern "C" {
    fn dm_log(format: *const c_char, ...);
    fn getenv(name: *const c_char) -> *mut c_char;
    fn getpagesize() -> i32;
    fn nvn_ft_hash(data: *const u8, len: usize) -> u64;
    fn nvn_dirty_now() -> u64;
    fn nvn_dirty_log_now() -> u64;
    fn nvn_dirty_log_take(cursor: *mut u64, pages: *mut usize, max: usize) -> i32;
    fn nvn_dirty_protect(addr: usize, len: usize);
    fn nvn_dirty_span(addr: usize, len: usize) -> *const c_void;
    fn nvn_dirty_since_span(span: *const c_void, addr: usize, len: usize, stamp: u64) -> i32;
    fn mtl_gpu_write_pending_range(lo: u64, len: u64) -> i32;
    fn mtl_gpu_write_wait_tex(texture: *const Texture);
    fn mtl_tex_cpu_rewritten(texture: *const Texture) -> i32;
    fn mtl_tex_cpu_flushed(texture: *const Texture) -> i32;
}

// Preserve the complete tex_t for replay, including opaque fields that can
// contain uninitialized layout padding. No borrowed guest object survives add.
#[repr(C)]
#[derive(Clone, Copy)]
struct Texture {
    magic: u32,
    d: TexDesc,
    has_layout: u8,
    mode: [MaybeUninit<u8>; 3],
    size: u64,
    storage: [MaybeUninit<u8>; 32],
    mem: *const u8,
    pool: *const PoolPrefix,
    placement: [MaybeUninit<u8>; 16],
    serial: u64,
}

#[repr(C)]
struct PoolPrefix {
    magic: u32,
    flags: u32,
    backing: [MaybeUninit<u8>; 16],
    vp: *const c_void,
}

const _: () = {
    assert!(size_of::<Texture>() == 128 && offset_of!(Texture, size) == 48);
    assert!(offset_of!(Texture, mem) == 88 && offset_of!(Texture, serial) == 120);
    assert!(offset_of!(PoolPrefix, vp) == 24);
};

// SAFETY: Registration ends under the registry lock before pool storage is
// freed. The poll lock extends the lifetime across out-of-lock Metal calls.
unsafe impl Send for Texture {}

fn enabled(name: &CStr) -> bool {
    let value = unsafe { getenv(name.as_ptr()) };
    value.is_null() || unsafe { CStr::from_ptr(value) } != c"0"
}
static DIRTY: LazyLock<bool> = LazyLock::new(|| enabled(c"DM_NVN_DIRTY_UPLOAD"));
static FLUSH: LazyLock<bool> = LazyLock::new(|| enabled(c"DM_NVN_FLUSH_UPLOAD"));
static PAGE: LazyLock<usize> = LazyLock::new(|| unsafe { getpagesize() as usize });

#[derive(Clone, Copy, Default)]
struct Span {
    lo: usize,
    hi: usize,
}

impl Span {
    fn new(lo: usize, len: u64) -> Self {
        Self {
            lo,
            hi: lo.wrapping_add(len as usize),
        }
    }

    fn len(self) -> usize {
        self.hi.saturating_sub(self.lo)
    }

    fn protect(self) {
        if self.hi > self.lo {
            unsafe { nvn_dirty_protect(self.lo, self.len()) };
        }
    }

    fn hash(self) -> u64 {
        if self.hi > self.lo {
            unsafe { nvn_ft_hash(ptr::with_exposed_provenance(self.lo), self.len()) }
        } else {
            0
        }
    }

    fn cells(self) -> core::ops::RangeInclusive<usize> {
        (self.lo >> CELL_SHIFT)..=(self.hi.wrapping_sub(1) >> CELL_SHIFT)
    }
}

// Half-open spans sorted by start. Adjacent publications coalesce, including
// those across neighboring pools. Finalization removes just its own interval.
static FLUSHED: Mutex<Vec<Span>> = Mutex::new(Vec::new());

#[unsafe(no_mangle)]
extern "C" fn feo_nvn_fl_add(mem: *const u8, len: u64) {
    if mem.is_null() || len == 0 {
        return;
    }
    let mut span = Span::new(mem.addr(), len);
    let mut list = FLUSHED.lock().unwrap();
    let i = list.partition_point(|s| s.hi < span.lo);
    if list
        .get(i)
        .is_some_and(|s| s.lo <= span.lo && span.hi <= s.hi)
    {
        return;
    }
    let mut j = i;
    while j < list.len() && list[j].lo <= span.hi {
        span.lo = span.lo.min(list[j].lo);
        span.hi = span.hi.max(list[j].hi);
        j += 1;
    }
    if i == j {
        list.insert(i, span);
    } else {
        list[i] = span;
        list.drain(i + 1..j);
    }
}

#[unsafe(no_mangle)]
extern "C" fn feo_nvn_fl_drop(mem: *const u8, len: u64) {
    let cut = Span::new(mem.addr(), len);
    let mut list = FLUSHED.lock().unwrap();
    let mut i = list.partition_point(|s| s.hi <= cut.lo);
    if i < list.len() && list[i].lo < cut.lo {
        let hi = list[i].hi;
        list[i].hi = cut.lo;
        i += 1;
        if hi > cut.hi {
            list.insert(i, Span { lo: cut.hi, hi });
            return;
        }
    }
    let j = i + list[i..].partition_point(|s| s.hi <= cut.hi);
    if j < list.len() && list[j].lo < cut.hi {
        list[j].lo = cut.hi;
    }
    list.drain(i..j);
}

#[unsafe(no_mangle)]
extern "C" fn nvn_flushed(mem: *const c_void, len: u64) -> i32 {
    let span = Span::new(mem.addr(), len);
    let list = FLUSHED.lock().unwrap();
    let i = list.partition_point(|s| s.hi <= span.lo);
    i32::from(list.get(i).is_some_and(|s| s.lo < span.hi))
}

const ALL: usize = 0;
const AUX: usize = 1;
const HOT: usize = 2;
const DEFERRED: usize = 3;
const ABSENT: usize = usize::MAX;

struct Entry {
    tex: Texture,
    stamp: u64,
    handle: usize,
    inner: Span,
    hashes: [u64; 2],
    mark: u64,
    pos: [usize; 4],
    edged: bool,
    strikes: [u8; 2],
    hot: u8,
    interior_only: bool,
}

static EDGE_SKIPS: AtomicU64 = AtomicU64::new(0);

impl Entry {
    fn range(&self) -> Span {
        Span::new(self.tex.mem.expose_provenance(), self.tex.size)
    }

    fn new(tex: Texture, dirty: bool) -> Self {
        let mem = Span::new(tex.mem.expose_provenance(), tex.size);
        let mask = *PAGE - 1;
        let inner = Span {
            lo: mem.lo.wrapping_add(mask) & !mask,
            hi: mem.hi & !mask,
        };
        let stamp = unsafe { nvn_dirty_now() };
        if dirty {
            mem.protect();
        }
        let handle = unsafe { nvn_dirty_span(mem.lo, mem.len()) }.expose_provenance();
        let mut entry = Self {
            tex,
            stamp,
            handle,
            inner,
            hashes: [0; 2],
            mark: 0,
            pos: [ABSENT; 4],
            edged: false,
            strikes: [0; 2],
            hot: 0,
            interior_only: false,
        };
        if dirty {
            entry.take_edges();
        }
        entry
    }

    fn edges(&self) -> [Span; 2] {
        let span = self.range();
        if self.inner.len() == 0 {
            [span, Span::default()]
        } else {
            [
                Span {
                    lo: span.lo,
                    hi: self.inner.lo,
                },
                Span {
                    lo: self.inner.hi,
                    hi: span.hi,
                },
            ]
        }
    }

    fn protected(&self) -> Span {
        if self.interior_only {
            return self.inner;
        }
        let mut span = self.range();
        if self.hot & 1 != 0 {
            if self.inner.len() == 0 {
                return Span::default();
            }
            span.lo = self.inner.lo;
        }
        if self.hot & 2 != 0 {
            span.hi = self.inner.hi;
        }
        span
    }

    fn dirty(&self, span: Span) -> bool {
        span.hi > span.lo
            && unsafe {
                nvn_dirty_since_span(
                    ptr::with_exposed_provenance(self.handle),
                    span.lo,
                    span.len(),
                    self.stamp,
                ) != 0
            }
    }

    fn take_edges(&mut self) {
        self.hashes = self.edges().map(Span::hash);
        self.edged = !self.dirty(self.protected());
    }

    fn hot_changed(&self, bytes: &mut usize) -> bool {
        if self.hot == 0 || !self.edged || self.interior_only {
            return false;
        }
        self.edges().into_iter().enumerate().any(|(i, edge)| {
            if self.hot & (1 << i) == 0 || edge.len() == 0 {
                return false;
            }
            *bytes += edge.len();
            edge.hash() != self.hashes[i]
        })
    }

    fn pending(&self) -> bool {
        unsafe { mtl_gpu_write_pending_range(self.tex.mem.addr() as u64, self.tex.size) != 0 }
    }

    // A write to a neighboring allocation dirties a shared page. After two
    // such events keep that edge writable and hash it on a bounded rotation.
    fn written(&mut self) -> bool {
        if self.hot_changed(&mut 0) {
            return true;
        }
        if !self.dirty(self.protected()) {
            return false;
        }
        if self.interior_only || !self.edged || self.dirty(self.inner) {
            return true;
        }
        let edges = self.edges();
        let dirty = [0, 1].map(|i| self.hot & (1 << i) == 0 && self.dirty(edges[i]));
        let changed = |hashes: [u64; 2]| edges.iter().zip(hashes).any(|(e, h)| e.hash() != h);
        // A pending copy could still replace the pre-copy bytes we just read.
        if changed(self.hashes) || self.pending() {
            return true;
        }
        for (i, fault) in dirty.into_iter().enumerate() {
            if fault {
                self.strikes[i] += 1;
                if self.strikes[i] >= 2 {
                    self.hot |= 1 << i;
                }
            }
        }
        let stamp = unsafe { nvn_dirty_now() };
        self.protected().protect();
        // Recheck at the old stamp to close the race with protection.
        if self.dirty(self.inner) || changed(self.hashes) {
            return true;
        }
        self.stamp = stamp;
        let count = EDGE_SKIPS.fetch_add(1, Relaxed).wrapping_add(1);
        if count <= 4 {
            let t = self.tex;
            unsafe {
                dm_log(c"[dm] [nvn] registered texture: only the pages it shares with other data were written, its bytes there unchanged: not taken as written (ser=%llu %ux%u format %#x, %llu so far)".as_ptr(), t.serial, t.d.width, t.d.height, t.d.format, count);
            }
        }
        false
    }
}

// Indices use stable, recycled slot numbers. Each list tracks its slot's
// position for O(1) removal, retaining the same swap order as NVN replay.
fn link(slots: &mut [Entry], list: &mut Vec<usize>, kind: usize, id: usize) {
    slots[id].pos[kind] = list.len();
    list.push(id);
}

fn unlink(slots: &mut [Entry], list: &mut Vec<usize>, kind: usize, id: usize) {
    let pos = core::mem::replace(&mut slots[id].pos[kind], ABSENT);
    list.swap_remove(pos);
    if let Some(&moved) = list.get(pos) {
        slots[moved].pos[kind] = pos;
    }
}

#[derive(Default)]
struct Watches {
    slots: Vec<Entry>,
    hot: Vec<usize>,
}

#[derive(Default)]
struct Registry {
    watches: Watches,
    free: Vec<usize>,
    serials: Index<u64, usize>,
    cells: Index<usize, Vec<usize>>,
    all: Vec<usize>,
    large: Vec<usize>,
    untracked: Vec<usize>,
    deferred: Vec<usize>,
}

static REGISTRY: LazyLock<Mutex<Registry>> = LazyLock::new(Mutex::default);
static LIVE: AtomicUsize = AtomicUsize::new(0);
static HOT_COUNT: AtomicUsize = AtomicUsize::new(0);
static DEFERRED_COUNT: AtomicUsize = AtomicUsize::new(0);

impl Watches {
    fn written(&mut self, id: usize) -> bool {
        let entry = &mut self.slots[id];
        let written = entry.written();
        if entry.hot != 0 && !entry.interior_only && entry.pos[HOT] == ABSENT {
            link(&mut self.slots, &mut self.hot, HOT, id);
            HOT_COUNT.store(self.hot.len(), Release);
        }
        written
    }

    fn remove_hot(&mut self, id: usize) {
        if self.slots[id].pos[HOT] != ABSENT {
            unlink(&mut self.slots, &mut self.hot, HOT, id);
            HOT_COUNT.store(self.hot.len(), Release);
        }
    }

    fn check(&mut self, id: usize, poll: &mut Poll) {
        if self.slots[id].mark == poll.seq {
            return;
        }
        self.slots[id].mark = poll.seq;
        if self.written(id) {
            poll.hits.push(Hit::from(&self.slots[id]));
        }
    }
}

impl Registry {
    fn insert(&mut self, entry: Entry) {
        let slots = &mut self.watches.slots;
        let id = match self.free.pop() {
            Some(i) => {
                slots[i] = entry;
                i
            }
            None => {
                slots.push(entry);
                slots.len() - 1
            }
        };
        link(slots, &mut self.all, ALL, id);
        self.serials.insert(slots[id].tex.serial, id);
        if slots[id].handle == 0 {
            link(slots, &mut self.untracked, AUX, id);
        } else if slots[id].tex.size > LARGE {
            link(slots, &mut self.large, AUX, id);
        } else {
            for cell in slots[id].range().cells() {
                self.cells.entry(cell).or_default().push(id);
            }
        }
        LIVE.store(self.all.len(), Release);
    }

    fn resume(&mut self, id: usize) {
        if self.watches.slots[id].pos[DEFERRED] != ABSENT {
            unlink(&mut self.watches.slots, &mut self.deferred, DEFERRED, id);
            DEFERRED_COUNT.store(self.deferred.len(), Release);
        }
    }

    fn remove(&mut self, id: usize) {
        self.watches.remove_hot(id);
        self.resume(id);
        let slots = &mut self.watches.slots;
        self.serials.remove(&slots[id].tex.serial);
        if slots[id].handle == 0 {
            unlink(slots, &mut self.untracked, AUX, id);
        } else if slots[id].tex.size > LARGE {
            unlink(slots, &mut self.large, AUX, id);
        } else {
            for cell in slots[id].range().cells() {
                let items = self.cells.get_mut(&cell).unwrap();
                let i = items.iter().position(|&item| item == id).unwrap();
                items.swap_remove(i);
                if items.is_empty() {
                    self.cells.remove(&cell);
                }
            }
        }
        unlink(slots, &mut self.all, ALL, id);
        self.free.push(id);
        LIVE.store(self.all.len(), Release);
    }

    fn remove_serial(&mut self, serial: u64) {
        if let Some(&id) = self.serials.get(&serial) {
            self.remove(id);
        }
    }

    fn written(&mut self, serial: u64) -> Option<usize> {
        let &id = self.serials.get(&serial)?;
        self.watches.written(id).then_some(id)
    }

    fn apply(&mut self, hit: &Hit, stamp: u64) {
        let Some(&id) = self.serials.get(&hit.tex.serial) else {
            return;
        };
        match hit.how {
            PENDING => {
                if self.watches.slots[id].pos[DEFERRED] == ABSENT {
                    link(&mut self.watches.slots, &mut self.deferred, DEFERRED, id);
                    DEFERRED_COUNT.store(self.deferred.len(), Release);
                }
            }
            GPU_NOW | ZERO => {
                self.resume(id);
                let entry = &mut self.watches.slots[id];
                entry.stamp = stamp;
                if hit.how == GPU_NOW && entry.inner.len() != 0 {
                    entry.interior_only = true;
                    self.watches.remove_hot(id);
                } else if !entry.interior_only {
                    entry.take_edges();
                }
            }
            _ => self.remove(id),
        }
    }
}

fn active() -> bool {
    (*FLUSH || *DIRTY) && LIVE.load(Acquire) != 0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_nvn_ft_add(texture: *const c_void) {
    let dirty = *DIRTY;
    if !*FLUSH && !dirty {
        return;
    }
    let t = unsafe { texture.cast::<Texture>().read_unaligned() };
    // Plain CPU-visible texels only. COMPRESSIBLE and IMAGE are still
    // eligible. Sparse, buffer, multisample and depth storage are not.
    if t.mem.is_null()
        || t.size == 0
        || t.pool.is_null()
        || t.has_layout != 0
        || t.d.target == TARGET_BUFFER
        || t.d.samples > 1
        || (0x31..=0x36).contains(&t.d.format)
        || t.d.flags & (LINEAR | LINEAR_RENDER_TARGET | DISPLAY | VIDEO_DECODE) != 0
        || !unsafe { (&raw const (*t.pool).vp).read_unaligned() }.is_null()
        || unsafe { (&raw const (*t.pool).flags).read_unaligned() } & CPU_NO_ACCESS != 0
    {
        return;
    }
    let entry = Entry::new(t, dirty);
    REGISTRY.lock().unwrap().insert(entry);
}

#[unsafe(no_mangle)]
extern "C" fn feo_nvn_ft_del(serial: u64) {
    if serial != 0 && active() {
        REGISTRY.lock().unwrap().remove_serial(serial);
    }
}

#[unsafe(no_mangle)]
extern "C" fn nvn_ft_tracked(serial: u64) -> i32 {
    i32::from(serial != 0 && active() && REGISTRY.lock().unwrap().serials.contains_key(&serial))
}

#[unsafe(no_mangle)]
extern "C" fn feo_nvn_ft_drop_pool(pool: *const c_void) {
    if pool.is_null() || !active() {
        return;
    }
    let _poll = POLL.lock().unwrap();
    let mut reg = REGISTRY.lock().unwrap();
    let mut i = 0;
    while i < reg.all.len() {
        let id = reg.all[i];
        if reg.watches.slots[id].tex.pool.cast::<c_void>() == pool {
            reg.remove(id);
        } else {
            i += 1;
        }
    }
}

struct Hit {
    tex: Texture,
    protection: Span,
    how: i32,
}

impl From<&Entry> for Hit {
    fn from(entry: &Entry) -> Self {
        Self {
            tex: entry.tex,
            protection: entry.protected(),
            how: 0,
        }
    }
}

impl Hit {
    fn rewrite(&mut self) -> u64 {
        let stamp = unsafe { nvn_dirty_now() };
        self.protection.protect();
        self.how = unsafe { mtl_tex_cpu_rewritten(&self.tex) };
        stamp
    }
}

// Serialize resolution and flush with pool destruction. Lock order is POLL,
// REGISTRY, then Metal's storage lock. Release REGISTRY around replay, which
// can itself query or remove a serial. Revalidate each snapshot on return.
#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_ft_written(texture: *const c_void) -> i32 {
    if !*DIRTY {
        return 0;
    }
    let serial = unsafe { (&raw const (*texture.cast::<Texture>()).serial).read_unaligned() };
    if serial == 0 || LIVE.load(Acquire) == 0 || REGISTRY.lock().unwrap().written(serial).is_none()
    {
        return 0;
    }
    let _poll = POLL.lock().unwrap();
    let mut hit = {
        let mut reg = REGISTRY.lock().unwrap();
        let Some(id) = reg.written(serial) else {
            return 0;
        };
        Hit::from(&reg.watches.slots[id])
    };
    let mut stamp = hit.rewrite();
    if hit.how == PENDING {
        unsafe { mtl_gpu_write_wait_tex(&hit.tex) };
        stamp = hit.rewrite();
    }
    REGISTRY.lock().unwrap().apply(&hit, stamp);
    i32::from(hit.how == UPLOADED)
}

#[unsafe(no_mangle)]
extern "C" fn feo_nvn_ft_flush(mem: *const u8, len: u64) {
    if !*FLUSH || mem.is_null() || len == 0 || LIVE.load(Acquire) == 0 {
        return;
    }
    let flush = Span::new(mem.addr(), len);
    let mut poll = POLL.lock().unwrap();
    poll.hits.clear();
    {
        let reg = REGISTRY.lock().unwrap();
        for &id in &reg.all {
            let entry = &reg.watches.slots[id];
            let span = entry.range();
            if span.lo < flush.hi && flush.lo < span.hi {
                poll.hits.push(Hit::from(entry));
            }
        }
    }
    if poll.hits.is_empty() {
        return;
    }
    for hit in &mut poll.hits {
        hit.how = unsafe { mtl_tex_cpu_flushed(&hit.tex) };
    }
    let mut reg = REGISTRY.lock().unwrap();
    for hit in &poll.hits {
        if !matches!(hit.how, GPU_NOW | ZERO) {
            reg.remove_serial(hit.tex.serial);
        }
    }
}

#[derive(Default)]
struct Poll {
    checked: u64,
    cursor: u64,
    seq: u64,
    full_cursor: usize,
    full_left: usize,
    hot_cursor: usize,
    uploaded: u64,
    kept: u64,
    hits: Vec<Hit>,
}
static POLL: LazyLock<Mutex<Poll>> = LazyLock::new(Mutex::default);

impl Poll {
    fn scan(&mut self, reg: &mut Registry, dirty: bool, overflow: bool, pages: &[usize]) {
        // GPU-deferred writes may finish without a host page fault.
        let mut i = 0;
        while i < reg.deferred.len() {
            let id = reg.deferred[i];
            if reg.watches.slots[id].pending() {
                i += 1;
            } else {
                reg.resume(id);
                reg.watches.check(id, self);
            }
        }

        let watches = &mut reg.watches;
        let mut bytes = 0;
        for _ in 0..watches.hot.len() {
            if bytes >= HOT_BYTES {
                break;
            }
            if self.hot_cursor >= watches.hot.len() {
                self.hot_cursor = 0;
            }
            let id = watches.hot[self.hot_cursor];
            self.hot_cursor += 1;
            let entry = &mut watches.slots[id];
            if entry.hot_changed(&mut bytes) {
                entry.mark = self.seq;
                self.hits.push(Hit::from(&*entry));
            }
        }

        if overflow {
            self.full_left = reg.all.len();
        }
        self.full_left = self.full_left.min(reg.all.len());
        // New faults still get priority while a previous overflow is draining.
        if dirty && !overflow {
            for &id in &reg.untracked {
                watches.check(id, self);
            }
            if !pages.is_empty() {
                let page = *PAGE;
                for &id in &reg.large {
                    let entry = &watches.slots[id];
                    if entry.mark == self.seq {
                        continue;
                    }
                    let span = entry.range();
                    let i = pages.partition_point(|p| p.wrapping_add(page) <= span.lo);
                    if i < pages.len() && pages[i] < span.hi {
                        watches.check(id, self);
                    }
                }
                for group in pages.chunk_by(|a, b| a >> CELL_SHIFT == b >> CELL_SHIFT) {
                    let Some(ids) = reg.cells.get(&(group[0] >> CELL_SHIFT)) else {
                        continue;
                    };
                    for &id in ids {
                        let entry = &watches.slots[id];
                        if entry.mark == self.seq {
                            continue;
                        }
                        let span = entry.range();
                        if group
                            .iter()
                            .any(|&p| p < span.hi && p.wrapping_add(page) > span.lo)
                        {
                            watches.check(id, self);
                        }
                    }
                }
            }
        }

        let mut scanned = 0;
        while self.full_left != 0 && scanned < POLL_BYTES {
            if self.full_cursor >= reg.all.len() {
                self.full_cursor = 0;
            }
            let id = reg.all[self.full_cursor];
            self.full_cursor += 1;
            self.full_left -= 1;
            scanned += watches.slots[id].tex.size;
            watches.check(id, self);
        }
    }

    fn resolve(&mut self) {
        if self.hits.is_empty() {
            return;
        }
        {
            let reg = REGISTRY.lock().unwrap();
            self.hits.retain_mut(|hit| {
                let Some(&id) = reg.serials.get(&hit.tex.serial) else {
                    return false;
                };
                *hit = Hit::from(&reg.watches.slots[id]);
                true
            });
        }
        if self.hits.is_empty() {
            return;
        }
        // One stamp for the batch. Arm every range before submitting the first
        // rewrite so overlapping textures observe the same publication.
        let stamp = unsafe { nvn_dirty_now() };
        for hit in &self.hits {
            hit.protection.protect();
        }
        for hit in &mut self.hits {
            let t = &hit.tex;
            hit.how = unsafe { mtl_tex_cpu_rewritten(t) };
            match hit.how {
                UPLOADED => {
                    self.uploaded = self.uploaded.wrapping_add(1);
                    if self.uploaded <= 4 {
                        unsafe {
                            dm_log(c"[dm] [nvn] registered texture written by the CPU after its first use: uploaded from its storage (ser=%llu %ux%ux%u format %#x levels %u, %llu bytes; %llu so far)".as_ptr(),
                                t.serial, t.d.width, t.d.height, t.d.depth, t.d.format, t.d.levels, t.size, self.uploaded);
                        }
                    }
                }
                GPU_NOW => {
                    self.kept = self.kept.wrapping_add(1);
                    if self.kept <= 4 {
                        unsafe {
                            dm_log(c"[dm] [nvn] registered texture written by the CPU after its first use, left to the GPU until the CPU rewrites it (the GPU wrote its storage after the CPU): ser=%llu %ux%ux%u format %#x levels %u, %llu bytes (%llu so far, %llu uploaded)".as_ptr(),
                                t.serial, t.d.width, t.d.height, t.d.depth, t.d.format, t.d.levels, t.size, self.kept, self.uploaded);
                        }
                    }
                }
                _ => (),
            }
        }
        let mut reg = REGISTRY.lock().unwrap();
        for hit in &self.hits {
            reg.apply(hit, stamp);
        }
    }

    fn run(&mut self) {
        let now = unsafe { nvn_dirty_now() };
        let log = unsafe { nvn_dirty_log_now() };
        let dirty = self.checked != now || self.cursor != log || self.full_left != 0;
        if !dirty && HOT_COUNT.load(Acquire) == 0 && DEFERRED_COUNT.load(Acquire) == 0 {
            return;
        }
        let mut pages = [0usize; 512];
        let count = if dirty {
            self.checked = now;
            unsafe { nvn_dirty_log_take(&mut self.cursor, pages.as_mut_ptr(), pages.len()) }
        } else {
            0
        };
        let pages = &mut pages[..count.max(0) as usize];
        pages.sort_unstable();
        let mut unique = 0;
        for i in 0..pages.len() {
            if unique == 0 || pages[unique - 1] != pages[i] {
                pages[unique] = pages[i];
                unique += 1;
            }
        }
        self.seq = self.seq.wrapping_add(1);
        self.hits.clear();
        self.scan(
            &mut REGISTRY.lock().unwrap(),
            dirty,
            count < 0,
            &pages[..unique],
        );
        self.resolve();
    }
}

#[unsafe(no_mangle)]
extern "C" fn nvn_ft_poll() {
    if *DIRTY && LIVE.load(Acquire) != 0 {
        POLL.lock().unwrap().run();
    }
}

#[unsafe(no_mangle)]
extern "C" fn feo_nvn_reset_upload() {
    {
        let mut poll = POLL.lock().unwrap();
        let mut reg = REGISTRY.lock().unwrap();
        *reg = Registry::default();
        LIVE.store(0, Release);
        HOT_COUNT.store(0, Release);
        DEFERRED_COUNT.store(0, Release);
        *poll = Poll::default();
    }
    *FLUSHED.lock().unwrap() = Vec::new();
}
