// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Texture storage aliases for Metal replay. Both indices use one dense
//! position table per texture ID and swap-remove entries within each address.
//! Registrations hold the renderer lock first. Lookups need only a leaf lock.
//! The writer map, hot bitmap and dirty list belong to the submit thread.

use crate::{
    layout::{
        TexDesc, TexLayout, g_nvn_fmt_lut, nvn_tex_level_gobs, nvn_tex_level_offset,
        nvn_tex_level_tiles,
    },
    metal_helpers::{Map, nvn_hm_del, nvn_hm_get, nvn_hm_put},
};
use core::{
    ffi::c_void,
    marker::PhantomData,
    mem::{MaybeUninit, offset_of},
    ptr, slice,
    sync::atomic::{
        AtomicU32, AtomicU64,
        Ordering::{Relaxed, Release},
    },
};

type Address = *const u8;
const D2: i32 = 1;
const ARRAY: i32 = 4;
const CUBE: i32 = 8;
const LINEAR: i32 = 0x50;
const COMPRESSIBLE: i32 = 8;

#[repr(C)]
#[derive(Clone, Copy)]
struct Texture {
    magic: MaybeUninit<u32>,
    desc: TexDesc,
    mode: MaybeUninit<[u8; 4]>,
    layout: TexLayout,
    mem: Address,
    pool: Address,
    extra: MaybeUninit<[u64; 2]>,
    serial: u64,
}

impl Texture {
    // Negative for compressed blocks, positive for their uncompressed views.
    #[inline]
    fn kind(&self) -> i32 {
        let d = &self.desc;
        if self.mem.is_null()
            || !matches!(d.target, D2 | CUBE | ARRAY)
            || d.samples > 1
            || d.flags & LINEAR != 0
        {
            return 0;
        }
        let Some(f) = g_nvn_fmt_lut.get(d.format as usize) else {
            return 0;
        };
        match (f.bw, f.bh, f.bpb) {
            (4, 4, 8 | 16) if (0x41..=0x50).contains(&d.format) => -i32::from(f.bpb),
            (1, 1, 8 | 16) => i32::from(f.bpb),
            _ => 0,
        }
    }

    #[inline]
    fn paired(&self, kind: i32, other: &Texture) -> bool {
        if self.serial == other.serial || self.mem != other.mem || kind != -other.kind() {
            return false;
        }
        let (bc, plain) = if kind < 0 {
            (self, other)
        } else {
            (other, self)
        };
        let (a, b) = (&bc.desc, &plain.desc);
        if a.width.div_ceil(4) != b.width || a.height.div_ceil(4) != b.height {
            return false;
        }
        if a.target == D2 || b.target == D2 {
            return a.target == b.target;
        }
        b.target == ARRAY
            && bc.layout.layers == plain.layout.layers
            && bc.layout.layer_size == plain.layout.layer_size
            && a.gob_order == b.gob_order
            && a.levels == b.levels
            && a.levels <= u32::BITS
            && (0..a.levels).all(|level| levels_match(a, b, level))
    }
}

fn levels_match(a: &TexDesc, b: &TexDesc, level: u32) -> bool {
    let mip = |n: u32| (n >> level).max(1);
    if mip(a.width).div_ceil(4) != mip(b.width) || mip(a.height).div_ceil(4) != mip(b.height) {
        return false;
    }
    let tiles = |desc: &TexDesc| {
        let (mut h, mut d) = (0, 0);
        unsafe { nvn_tex_level_tiles(desc, level, &mut h, &mut d) };
        (h, d)
    };
    unsafe {
        tiles(a) == tiles(b)
            && nvn_tex_level_offset(a, level) == nvn_tex_level_offset(b, level)
            && nvn_tex_level_gobs(a, level) == nvn_tex_level_gobs(b, level)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_bcp_kind(t: *const Texture) -> i32 {
    unsafe { t.as_ref() }.map_or(0, Texture::kind)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn ua_kind_desc(desc: *const TexDesc) -> i32 {
    let Some(d) = (unsafe { desc.as_ref() }) else {
        return 0;
    };
    if d.target != D2 || d.samples > 1 || d.flags & LINEAR != 0 || (0x31..=0x36).contains(&d.format)
    {
        return 0;
    }
    match g_nvn_fmt_lut.get(d.format as usize) {
        Some(f) if f.bw == 1 && f.bh == 1 && f.bpb.is_power_of_two() && f.bpb <= 16 => {
            i32::from(f.bpb)
        }
        _ => 0,
    }
}

// Two compressible targets carry independent, format-specific compression tags.
#[inline]
fn compatible(a: &TexDesc, ba: i32, b: &TexDesc, bb: i32) -> bool {
    a.flags & b.flags & COMPRESSIBLE == 0
        && ba > 0
        && bb > 0
        && a.format != b.format
        && a.height == b.height
        && u64::from(a.width) * ba as u64 == u64::from(b.width) * bb as u64
}

#[unsafe(no_mangle)]
unsafe extern "C" fn ua_compat_desc(a: &TexDesc, ba: i32, b: &TexDesc, bb: i32) -> i32 {
    compatible(a, ba, b, bb).into()
}

unsafe extern "C" {
    fn os_unfair_lock_lock(lock: *mut u32);
    fn os_unfair_lock_unlock(lock: *mut u32);
    fn realloc(p: *mut c_void, len: usize) -> *mut c_void;
    fn free(p: *mut c_void);
    static feo_alias_bc: Pairs;
    static feo_alias_ua: Aliases;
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

// All variable-size arrays and cells are malloc-owned for nvn_teardown.inc.
// Lengths are u32 and the largest element is 136 bytes on this 64-bit host.
unsafe fn resize<T>(old: *mut T, bytes: usize) -> *mut T {
    let new = unsafe { realloc(old.cast(), bytes) };
    if new.is_null() {
        std::process::abort();
    }
    new.cast()
}

fn doubled(n: u32, min: u32) -> u32 {
    n.checked_mul(2)
        .unwrap_or_else(|| std::process::abort())
        .max(min)
}

unsafe fn grow_zeroed<T>(data: &mut *mut T, n: &mut u32, at: u32) {
    if at < *n {
        return;
    }
    let count = doubled(*n, 1024.max(at + 1));
    unsafe {
        *data = resize(*data, count as usize * size_of::<T>());
        data.add(*n as usize).write_bytes(0, (count - *n) as usize);
    }
    *n = count;
}

#[repr(C)]
struct List<T> {
    data: *mut *mut T,
    len: *mut u32,
    cap: *mut u32,
}
impl<T: Copy> List<T> {
    unsafe fn push(&self, value: T, min: u32) {
        unsafe {
            let n = *self.len;
            if n == *self.cap {
                *self.cap = doubled(n, min);
                *self.data = resize(*self.data, *self.cap as usize * size_of::<T>());
            }
            (*self.data).add(n as usize).write(value);
            *self.len = n + 1;
        }
    }

    unsafe fn items(&self) -> &[T] {
        unsafe {
            if *self.len == 0 {
                return &[];
            }
            slice::from_raw_parts(*self.data, *self.len as usize)
        }
    }
}

#[repr(C)]
struct Position {
    mem: Address,
    slot: u32,
    // One-based index in the paired uncompressed list. This uses the spare
    // word in each 16-byte position, so a ring needs no second allocation.
    paired: u32,
}
#[repr(C)]
struct Positions {
    data: *mut Position,
    len: u32,
}

impl Positions {
    unsafe fn find<T>(&self, mem: Address, id: i32, entries: &[Entry<T>]) -> Option<usize> {
        if id as u32 >= self.len {
            return None;
        }
        let pos = unsafe { &*self.data.add(id as usize) };
        let i = pos.slot as usize;
        (pos.mem == mem && entries.get(i)?.id == id).then_some(i)
    }

    unsafe fn set(&mut self, id: i32, mem: Address, slot: u32) {
        if id < 0 {
            return;
        }
        unsafe {
            grow_zeroed(&mut self.data, &mut self.len, id as u32);
            let pos = &mut *self.data.add(id as usize);
            pos.mem = mem;
            pos.slot = slot;
            // Moving an entry in its address cell leaves its paired slot intact.
        }
    }
}

#[repr(C)]
struct Cell {
    len: u32,
    cap: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct Entry<T> {
    id: i32,
    value: T,
}
#[repr(C)]
struct Key {
    mem: Address,
    compressed: u64, // Plain aliases use just the leading pointer as their key.
}
impl Key {
    fn bytes(&self) -> *const u8 {
        ptr::from_ref(self).cast()
    }
}

#[repr(C)]
struct Index {
    map: *mut Map,
    positions: *mut Positions,
    lock: *mut u32,
    generation: *mut AtomicU64,
}

// Each cell is a header followed by cap entries. Its contents may be borrowed
// only while this lock is held and until the next potentially resizing edit.
struct Locked<'a, T> {
    index: &'a Index,
    _guard: Lock,
    _type: PhantomData<T>,
}

impl<'a, T: Copy> Locked<'a, T> {
    unsafe fn new(index: &'a Index) -> Self {
        Self {
            index,
            _guard: unsafe { Lock::acquire(index.lock) },
            _type: PhantomData,
        }
    }

    fn cell(&self, key: &Key) -> *mut Cell {
        unsafe { nvn_hm_get(self.index.map, key.bytes()).cast() }
    }

    unsafe fn entries_at(&self, cell: *const Cell) -> &[Entry<T>] {
        if cell.is_null() {
            return &[];
        }
        unsafe { slice::from_raw_parts(cell.add(1).cast(), (*cell).len as usize) }
    }

    fn entries(&self, key: &Key) -> &[Entry<T>] {
        unsafe { self.entries_at(self.cell(key)) }
    }

    fn find(&self, key: &Key, id: i32) -> Option<&T> {
        let entries = self.entries(key);
        let slot = unsafe { (*self.index.positions).find(key.mem, id, entries) }?;
        Some(&entries[slot].value)
    }

    fn update(&mut self, key: &Key, id: i32, value: Option<&T>, same: fn(&T, &T) -> bool) -> bool {
        let mut cell = self.cell(key);
        let positions = unsafe { &mut *self.index.positions };
        let entries = unsafe { self.entries_at(cell) };
        let n = entries.len();
        let at = unsafe { positions.find(key.mem, id, entries) };
        if let Some(value) = value {
            let i = at.unwrap_or(n);
            if i < n && same(&entries[i].value, value) {
                return false;
            }
            unsafe {
                if i == n {
                    if cell.is_null() || (*cell).cap as usize == n {
                        let cap = doubled(n as u32, 2);
                        cell = resize(
                            cell,
                            size_of::<Cell>() + cap as usize * size_of::<Entry<T>>(),
                        );
                        (*cell).cap = cap;
                        nvn_hm_put(self.index.map, key.bytes(), cell.cast());
                    }
                    (*cell).len = n as u32 + 1;
                }
                cell.add(1)
                    .cast::<Entry<T>>()
                    .add(i)
                    .write(Entry { id, value: *value });
                positions.set(id, key.mem, i as u32);
            }
        } else if let Some(i) = at {
            unsafe {
                positions.set(id, ptr::null(), 0);
                if i != n - 1 {
                    let last = entries[n - 1];
                    cell.add(1).cast::<Entry<T>>().add(i).write(last);
                    positions.set(last.id, key.mem, i as u32);
                }
                if n == 1 {
                    free(nvn_hm_del(self.index.map, key.bytes()));
                } else {
                    (*cell).len -= 1;
                }
            }
        } else {
            return false;
        }
        true
    }
}

#[repr(C)]
struct Pairs {
    index: Index,
    uncompressed: List<Entry<Texture>>,
    live: *mut AtomicU32,
}

impl Pairs {
    // The flat list keeps seen-mask scans proportional to paired textures.
    // ID positions are allocated before adding a pair and survive removal
    // from its cell, so both directions of this index can be fixed in O(1).
    unsafe fn track(&self, id: i32, value: Option<&Texture>) {
        let list = &self.uncompressed;
        unsafe {
            let positions = &mut *self.index.positions;
            let entries = list.items();
            let slot = if id as u32 >= positions.len {
                // Negative synthetic IDs have no position table entry.
                entries.iter().position(|entry| entry.id == id)
            } else {
                let pos = &*positions.data.add(id as usize);
                pos.paired.checked_sub(1).map(|n| n as usize)
            };
            if let Some(i) = slot {
                let entry = (*list.data).add(i);
                if let Some(t) = value {
                    (*entry).value = *t;
                } else {
                    let last = entries[entries.len() - 1];
                    *list.len -= 1;
                    if i != *list.len as usize {
                        entry.write(last);
                        if (last.id as u32) < positions.len {
                            (*positions.data.add(last.id as usize)).paired = i as u32 + 1;
                        }
                    }
                    if (id as u32) < positions.len {
                        (*positions.data.add(id as usize)).paired = 0;
                    }
                }
            } else if let Some(t) = value {
                list.push(Entry { id, value: *t }, 16);
                if (id as u32) < positions.len {
                    (*positions.data.add(id as usize)).paired = *list.len;
                }
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_bcp_idx(id: i32, t: &Texture, add: i32) {
    let kind = t.kind();
    if kind == 0 {
        return;
    }
    let pairs = unsafe { &feo_alias_bc };
    let mut index = unsafe { Locked::<Texture>::new(&pairs.index) };
    let key = Key {
        mem: t.mem,
        compressed: (kind < 0).into(),
    };
    if !index.update(&key, id, (add != 0).then_some(t), |_, _| false) {
        return;
    }
    unsafe {
        (*pairs.live).store((*pairs.index.map).n, Release);
        if add == 0 {
            if kind > 0 {
                pairs.track(id, None);
            }
            return;
        }
        let mut paired = false;
        for other in index.entries(&Key {
            mem: t.mem,
            compressed: (kind > 0).into(),
        }) {
            if t.paired(kind, &other.value) {
                paired = true;
                if kind > 0 {
                    pairs.track(id, Some(t));
                    break;
                }
                pairs.track(other.id, Some(&other.value));
            }
        }
        if paired {
            (*pairs.index.generation).fetch_add(1, Release);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_bcp_find(t: &Texture, out: *mut Texture) -> i32 {
    let kind = t.kind();
    if kind == 0 {
        return 0;
    }
    let index = unsafe { Locked::<Texture>::new(&feo_alias_bc.index) };
    for other in index.entries(&Key {
        mem: t.mem,
        compressed: (kind > 0).into(),
    }) {
        if t.paired(kind, &other.value) {
            unsafe { out.write(other.value) };
            return 1;
        }
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_bcp_seen(words: *const AtomicU32, count: u32, out: *mut Texture) -> i32 {
    if words.is_null() {
        return 0;
    }
    let pairs = unsafe { &feo_alias_bc };
    let _guard = unsafe { Lock::acquire(pairs.index.lock) };
    let mut n = 0;
    for entry in unsafe { pairs.uncompressed.items() } {
        let i = entry.id as u32;
        if i >> 5 >= count {
            continue;
        }
        let word = unsafe { &*words.add((i >> 5) as usize) };
        let mask = 1 << (i & 31);
        if word.load(Relaxed) & mask != 0 {
            word.fetch_and(!mask, Relaxed);
            unsafe { out.add(n).write(entry.value) };
            n += 1;
            if n == 16 {
                break;
            }
        }
    }
    n as i32
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Plain {
    bpp: i32,
    desc: TexDesc,
}

impl Plain {
    fn same(a: &Self, b: &Self) -> bool {
        // TexDesc is ten contiguous words, including stride and packaged layout.
        let bytes = |d: &TexDesc| unsafe { ptr::from_ref(d).cast::<[u8; 40]>().read() };
        a.bpp == b.bpp && bytes(&a.desc) == bytes(&b.desc)
    }
}

#[repr(C)]
struct Writer {
    mem: Address,
    pool: Address,
    texture: Texture,
    root: *mut c_void,
    bpp: i32,
    generation: u64,
    barrier: u64,
    submission: u64,
    clear: u8,
    zero: u8,
    dirty: u8,
    synced: u8,
}

impl Writer {
    fn accepts(&self, plain: &Plain) -> bool {
        compatible(&self.texture.desc, self.bpp, &plain.desc, plain.bpp)
    }
}

#[repr(C)]
struct Event {
    mem: Address,
    id: i32,
}

const EVENTS: u32 = 2048;
const REBUILD: u64 = u64::MAX;

#[repr(C)]
struct Aliases {
    index: Index,
    events: *mut Event,
    count: *mut u32,
    overflow: *mut i32,
    writers: *mut Map,
    bits: *mut AtomicU64,
    hot: *mut *mut u64,
    words: *mut u32,
    n_hot: *mut u32,
    seen: *mut u64,
    generation: *mut u64,
    dirty: List<Address>,
    drop_lock: *mut u32,
    drops: List<Address>,
    queued: *mut AtomicU32,
}

const _: () = {
    assert!(size_of::<Texture>() == 128 && offset_of!(Texture, desc) == 4);
    assert!(offset_of!(Texture, layout) == 48 && offset_of!(Texture, mem) == 88);
    assert!(offset_of!(Texture, pool) == 96 && offset_of!(Texture, serial) == 120);
    assert!(size_of::<TexDesc>() == 40 && size_of::<Key>() == 16);
    assert!(size_of::<Position>() == 16);
    assert!(size_of::<Cell>() == 8 && size_of::<Entry<Texture>>() == 136);
    assert!(size_of::<Entry<Plain>>() == 48 && size_of::<Positions>() == 16);
    assert!(size_of::<Pairs>() == 64 && size_of::<Aliases>() == 176);
    assert!(size_of::<Event>() == 16 && size_of::<Writer>() == 192);
    assert!(offset_of!(Writer, texture) == 16 && offset_of!(Writer, generation) == 160);
    assert!(offset_of!(Writer, synced) == 187);
};

fn plain_key(mem: Address) -> Key {
    Key { mem, compressed: 0 }
}

impl Aliases {
    // Set on the replay thread and tested by registration threads. A positive
    // result queues a recheck against the authoritative writer and cell.
    fn bit(&self, mem: Address) -> (&AtomicU64, u64) {
        let h = (mem.addr() >> 8).wrapping_mul(11400714819323198485) >> 52;
        (unsafe { &*self.bits.add(h >> 6) }, 1 << (h & 63))
    }

    fn written(&self, mem: Address) -> bool {
        let (word, bit) = self.bit(mem);
        word.load(Relaxed) & bit != 0
    }

    fn mark_written(&self, mem: Address) {
        let (word, bit) = self.bit(mem);
        word.fetch_or(bit, Relaxed);
    }

    unsafe fn mark_hot(&self, id: i32, hot: bool) {
        if id < 0 {
            return;
        }
        let i = id as u32 >> 6;
        let mask = 1_u64 << (id & 63);
        unsafe {
            if i >= *self.words {
                if !hot {
                    return;
                }
                grow_zeroed(&mut *self.hot, &mut *self.words, i);
            }
            let word = &mut *(*self.hot).add(i as usize);
            if hot != (*word & mask != 0) {
                *word ^= mask;
                if hot {
                    *self.n_hot += 1;
                } else {
                    *self.n_hot -= 1;
                }
            }
        }
    }

    unsafe fn mark_aliases(&self, index: &Locked<'_, Plain>, w: &Writer) -> bool {
        let mut any = false;
        for r in index.entries(&plain_key(w.mem)) {
            let hot = w.accepts(&r.value);
            unsafe { self.mark_hot(r.id, hot) };
            any |= hot;
        }
        any
    }

    unsafe fn mark_dirty(&self, w: &mut Writer) {
        w.synced = 0;
        if w.dirty == 0 {
            w.dirty = 1;
            unsafe { self.dirty.push(w.mem, 32) };
        }
    }

    unsafe fn writer(&self, mem: Address) -> *mut Writer {
        unsafe { nvn_hm_get(self.writers, ptr::from_ref(&mem).cast()).cast() }
    }

    // Only registration changes at potentially written addresses are logged.
    // An ID may have moved since enqueue, so resolve it against its current cell.
    unsafe fn catch_up(&self, index: &Locked<'_, Plain>) {
        unsafe {
            let rebuild = *self.overflow != 0 || *self.seen == REBUILD;
            *self.seen = (*self.index.generation).load(Relaxed);
            let n = *self.count;
            *self.count = 0;
            if !rebuild {
                for ev in slice::from_raw_parts(self.events, n as usize) {
                    let hit = index.find(&plain_key(ev.mem), ev.id).and_then(|entry| {
                        self.writer(ev.mem).as_mut().filter(|w| w.accepts(entry))
                    });
                    self.mark_hot(ev.id, hit.is_some());
                    if let Some(w) = hit {
                        self.mark_dirty(w);
                    }
                }
                return;
            }
            *self.overflow = 0;
            if *self.n_hot != 0 {
                (*self.hot).write_bytes(0, *self.words as usize);
                *self.n_hot = 0;
            }
            for i in 0..(*self.writers).cap as usize {
                let w = (*self.writers).vals.add(i).read().cast::<Writer>();
                if let Some(w) = w.as_mut()
                    && self.mark_aliases(index, w)
                {
                    self.mark_dirty(w);
                }
            }
        }
    }

    // Hash deletion shifts subsequent entries backwards. Revisit the same
    // slot after deleting, then rebuild the filter and dirty queue in map order.
    unsafe fn remove_pools(&self, pools: &[Address]) {
        let map = self.writers;
        let mut removed = false;
        let mut i = 0;
        unsafe {
            while i < (*map).cap as usize {
                let w = (*map).vals.add(i).read().cast::<Writer>();
                if !w.is_null() && pools.contains(&(*w).pool) {
                    let key = (*w).mem;
                    free(nvn_hm_del(map, ptr::from_ref(&key).cast()));
                    removed = true;
                } else {
                    i += 1;
                }
            }
            if !removed {
                return;
            }
            for i in 0..64 {
                (*self.bits.add(i)).store(0, Relaxed);
            }
            *self.dirty.len = 0;
            for i in 0..(*map).cap as usize {
                let w = (*map).vals.add(i).read().cast::<Writer>();
                if let Some(w) = w.as_ref() {
                    self.mark_written(w.mem);
                    if w.dirty != 0 {
                        self.dirty.push(w.mem, 32);
                    }
                }
            }
            *self.seen = REBUILD;
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn ua_bit_test(mem: Address) -> i32 {
    unsafe { feo_alias_ua.written(mem) }.into()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_ua_reg_idx(id: i32, t: *const Texture, add: i32) {
    let Some(t) = (unsafe { t.as_ref() }) else {
        return;
    };
    let mem = t.mem;
    if mem.is_null() {
        return;
    }
    let bpp = unsafe { ua_kind_desc(&t.desc) };
    if bpp == 0 {
        return;
    }
    let state = unsafe { &feo_alias_ua };
    let mut index = unsafe { Locked::<Plain>::new(&state.index) };
    let value = Plain { bpp, desc: t.desc };
    if !index.update(
        &plain_key(mem),
        id,
        (add != 0).then_some(&value),
        Plain::same,
    ) || !state.written(mem)
    {
        return;
    }
    unsafe {
        let n = *state.count;
        if n == EVENTS {
            *state.overflow = 1;
        } else {
            state.events.add(n as usize).write(Event { mem, id });
            *state.count = n + 1;
        }
        (*state.index.generation).fetch_add(1, Release);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_ua_refresh() {
    unsafe {
        let state = &feo_alias_ua;
        state.catch_up(&Locked::<Plain>::new(&state.index));
    }
}

// Snapshot before resolving the Metal texture. Ending a pass can invalidate
// the writer map, so no borrowed writer pointer crosses that operation.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_ua_source(t: &Texture, clear_only: i32, out: *mut Writer) -> i32 {
    let state = unsafe { &feo_alias_ua };
    if !state.written(t.mem) {
        return 0;
    }
    let bytes = unsafe { ua_kind_desc(&t.desc) };
    if bytes == 0 {
        return 0;
    }
    let Some(w) = (unsafe { state.writer(t.mem).as_ref() }) else {
        return 0;
    };
    if (clear_only != 0 && w.clear == 0) || !compatible(&w.texture.desc, w.bpp, &t.desc, bytes) {
        return 0;
    }
    unsafe { out.copy_from_nonoverlapping(w, 1) };
    1
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_ua_candidates(
    w: &Writer,
    ids: *mut i32,
    active: i32,
    mask: u8,
    barrier: u64,
    submission: u64,
) -> i32 {
    // Keep the writer queued while it is a live render target, while its
    // submission has no intervening barrier, or for an already synced mask.
    if active != 0 || (w.barrier == barrier && w.submission == submission) || mask & !w.synced == 0
    {
        return -1;
    }
    let index = unsafe { Locked::<Plain>::new(&feo_alias_ua.index) };
    let mut n = 0;
    for r in index.entries(&plain_key(w.mem)) {
        if w.accepts(&r.value) {
            unsafe { ids.add(n).write(r.id) };
            n += 1;
            if n == 32 {
                break;
            }
        }
    }
    n as i32
}

// Called on the submit thread after resolving the base Metal texture. Keep
// its identity opaque and return the generation for the associated ARC stamp.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_ua_record(
    t: &Texture,
    root: *mut c_void,
    bpp: i32,
    barrier: u64,
    submission: u64,
    clear: i32,
    zero: i32,
) -> u64 {
    unsafe {
        let state = &feo_alias_ua;
        let mut w = state.writer(t.mem);
        let fresh = w.is_null();
        let dirty = if fresh {
            w = resize(ptr::null_mut(), size_of::<Writer>());
            0
        } else {
            (*w).dirty
        };
        let generation = (*state.generation).wrapping_add(1);
        *state.generation = generation;
        w.write(Writer {
            mem: t.mem,
            pool: t.pool,
            texture: *t,
            root,
            bpp,
            generation,
            barrier,
            submission,
            clear: (clear != 0).into(),
            zero: (clear != 0 && zero != 0).into(),
            dirty,
            synced: 0,
        });
        if fresh {
            nvn_hm_put(state.writers, ptr::from_ref(&t.mem).cast(), w.cast());
            state.mark_written(t.mem);
        }
        let has_alias = {
            let index = Locked::<Plain>::new(&state.index);
            if *state.count != 0 || *state.overflow != 0 || *state.seen == REBUILD {
                state.catch_up(&index);
            }
            state.mark_aliases(&index, &*w)
        };
        if has_alias {
            state.mark_dirty(&mut *w);
        }
        generation
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_ua_drop_pool(pool: Address) {
    if pool.is_null() {
        return;
    }
    unsafe {
        let state = &feo_alias_ua;
        let _guard = Lock::acquire(state.drop_lock);
        state.drops.push(pool, 16);
        (*state.queued).fetch_add(1, Release);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_ua_drain_drops() {
    let mut stack = [ptr::null(); 32];
    let heap;
    unsafe {
        let state = &feo_alias_ua;
        let guard = Lock::acquire(state.drop_lock);
        let drops = state.drops.items();
        let snapshot = if drops.len() <= stack.len() {
            stack[..drops.len()].copy_from_slice(drops);
            &stack[..drops.len()]
        } else {
            heap = drops.to_vec();
            heap.as_slice()
        };
        *state.drops.len = 0;
        (*state.queued).store(0, Relaxed);
        drop(guard);
        state.remove_pools(snapshot);
    }
}

// Each side expresses the same block in its own texels. An uncompressed
// pair can have different texel sizes but must agree on the byte row width.
#[repr(C)]
struct Level {
    width: usize,
    height: usize,
    bytes: usize,
    x: usize,
    y: usize,
    compressed: i32,
}

#[repr(C)]
#[derive(Default)]
struct Region {
    from: [usize; 3],
    to: [usize; 3],
    from_size: [usize; 3],
    to_size: [usize; 3],
    row: usize,
    image: usize,
}
const _: () = {
    assert!(size_of::<Level>() == 48 && size_of::<Region>() == 112);
    assert!(offset_of!(Region, row) == 96);
};

impl Level {
    fn unit(&self, bytes: usize) -> [usize; 2] {
        if self.compressed != 0 {
            [4, 4]
        } else {
            [bytes / self.bytes, 1]
        }
    }

    fn remaining(&self, [w, h]: [usize; 2]) -> [usize; 2] {
        [
            self.width.div_ceil(w).saturating_sub(self.x),
            self.height.div_ceil(h).saturating_sub(self.y),
        ]
    }

    fn clip(&self, [w, h]: [usize; 2], nx: usize, ny: usize) -> ([usize; 3], [usize; 3]) {
        let (x, y) = (self.x * w, self.y * h);
        let width = nx.saturating_mul(w).min(self.width - x);
        let height = ny.saturating_mul(h).min(self.height - y);
        ([x, y, 0], [width, height, 1])
    }
}

// Invalid formats return failure. A valid but empty overlap succeeds with
// zero image bytes, so the caller can skip encoding a staging-buffer copy.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_bcp_geom(
    from: Level,
    to: Level,
    nx: usize,
    ny: usize,
    out: *mut Region,
) -> i32 {
    let bytes = from.bytes.max(to.bytes);
    let compressed = from.compressed != 0 || to.compressed != 0;
    if (from.compressed != 0 && to.compressed != 0)
        || from.bytes == 0
        || to.bytes == 0
        || !bytes.is_multiple_of(from.bytes)
        || !bytes.is_multiple_of(to.bytes)
        || (compressed && (from.bytes != to.bytes || !matches!(bytes, 8 | 16)))
    {
        return 0;
    }
    let (a, b) = (from.unit(bytes), to.unit(bytes));
    if !compressed
        && (!from.width.is_multiple_of(a[0])
            || !to.width.is_multiple_of(b[0])
            || from.width / a[0] != to.width / b[0])
    {
        unsafe { out.write(Region::default()) };
        return 0;
    }
    let [fw, fh] = from.remaining(a);
    let [tw, th] = to.remaining(b);
    let nx = nx.min(fw).min(tw);
    let ny = ny.min(fh).min(th);
    if nx == 0 || ny == 0 {
        unsafe { out.write(Region::default()) };
        return 1;
    }
    let Some(row) = nx.checked_mul(bytes) else {
        return 0;
    };
    let Some(image) = row.checked_mul(ny) else {
        return 0;
    };
    let (from, from_size) = from.clip(a, nx, ny);
    let (to, to_size) = to.clip(b, nx, ny);
    unsafe {
        out.write(Region {
            from,
            to,
            from_size,
            to_size,
            row,
            image,
        })
    };
    1
}
