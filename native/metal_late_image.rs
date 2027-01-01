// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Bindless image tables. The replay thread holds g_rmu while walking
//! registrations. The renderer owns the arrays (also used by teardown),
//! the Metal objects, and the ring readers with their publication fences.
use core::{ffi::c_void, mem, ptr, slice};

const SLOTS: usize = 16;
const LIMIT: usize = 32768;
type Binding = *const c_void;
type Buffer = *mut c_void;

unsafe extern "C" {
    fn dm_log(format: *const core::ffi::c_char, ...);
    fn realloc(p: *mut c_void, n: usize) -> *mut c_void;
    fn free(p: *mut c_void);
}

#[cold]
unsafe fn resize<T>(p: &mut *mut T, n: usize) {
    let Some(bytes) = n.checked_mul(size_of::<T>()) else {
        std::process::abort()
    };
    let next = unsafe { realloc(p.cast(), bytes) };
    if next.is_null() {
        unsafe {
            dm_log(
                c"[dm] [nvn-mtl] FATAL no memory for image pool lists (%zu bytes)".as_ptr(),
                bytes,
            )
        };
        std::process::abort();
    }
    *p = next.cast();
}

// These fields are separate globals in the renderer. The pointers are
// stable across resets, including when the backing allocations change.
#[repr(C)]
struct ListRef {
    ids: *mut *mut i32,
    n: *mut i32,
    cap: *mut i32,
}

impl ListRef {
    unsafe fn add(&self, id: i32) {
        unsafe {
            let n = *self.n;
            if n == *self.cap {
                *self.cap = n.saturating_mul(2).max(64);
                resize(&mut *self.ids, *self.cap as usize);
            }
            (*self.ids).add(n as usize).write(id);
            *self.n = n + 1;
        }
    }

    unsafe fn values(&self) -> &[i32] {
        unsafe { prefix(*self.ids, *self.n) }
    }
}

// The four explicit lists are ordered by first sighting. A re-registration
// can add the same ID to another list, but never removes the earlier entry.
// The shader walk therefore checks current eligibility even on a cache hit.
#[repr(C)]
struct Index {
    lists: [ListRef; 4],
    bits: *mut *mut u8,
    cap: *mut i32,
    generation: *mut u64,
    implicit: *mut i32,
}

#[repr(C)]
struct Registry {
    candidates: *const Index,
    explicit: *const Index,
    delta: *mut *mut i32,
    capacity: *mut usize,
    generation: extern "C" fn() -> u64,
    reg: extern "C" fn(u64, &mut i32, &mut i32) -> i32,
    head: extern "C" fn(u64) -> i32,
    policy: *const Policy,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Key {
    dtt: i32,
    dpf: i32,
    rw: i32,
    atom: i32,
    base: i32,
}

#[repr(C)]
struct Query<'a> {
    registry: &'a Registry,
    rows: *const Descriptor,
    binding: Binding,
    rg: u64,
    sg: u64,
    need_rg: u64,
    key: Key,
    count: i32,
    implicit: i32,
}

impl Query<'_> {
    fn in_range(&self, id: i32) -> bool {
        (self.key.base..self.count).contains(&id)
    }

    fn update(&self, explicit: bool) -> &Index {
        let reg = self.registry;
        let rg = (reg.generation)();
        let mode = if explicit { -1 } else { self.implicit };
        // SAFETY: g_rmu prevents changes to the registry and its lists
        // during the scan. An implicit index has only its first list.
        unsafe {
            let index = &*if explicit {
                reg.explicit
            } else {
                reg.candidates
            };
            let old = *index.generation;
            let same = explicit || *index.implicit == mode;
            if same && old == rg {
                return index;
            }
            let add = |id: i32| {
                if !(0..self.count).contains(&id) {
                    return;
                }
                let cap = *index.cap;
                let prior = if id < cap {
                    *(*index.bits).add(id as usize)
                } else {
                    0
                };
                if prior == if explicit { 15 } else { 1 } {
                    return;
                }
                let mut missing =
                    (*self.rows.add(id as usize)).classify(&*reg.policy, mode, prior) & !prior;
                if missing == 0 {
                    return;
                }
                if id >= cap {
                    let size = id as usize + 4096;
                    resize(&mut *index.bits, size);
                    (*index.bits)
                        .add(cap as usize)
                        .write_bytes(0, size - cap as usize);
                    *index.cap = size as i32;
                }
                *(*index.bits).add(id as usize) = prior | missing;
                while missing != 0 {
                    index.lists[missing.trailing_zeros() as usize].add(id);
                    missing &= missing - 1;
                }
            };
            let known = same && old != 0 && reg.registrations(old, rg, add).is_some();
            if !known {
                if *index.cap != 0 {
                    (*index.bits).write_bytes(0, *index.cap as usize);
                }
                for list in &index.lists[..if explicit { 4 } else { 1 }] {
                    *list.n = 0;
                }
                (0..self.count).for_each(add);
            }
            *index.generation = rg;
            if !explicit {
                *index.implicit = mode;
            }
            index
        }
    }

    // Both patching and preparation consume the same ordered registration
    // and serial history. Preserve duplicates (writes may change a view).
    fn changes(&self, rg: u64, sg: u64) -> Option<(Changes<'_>, bool)> {
        if self.sg.wrapping_sub(sg) >= LIMIT as u64 {
            return None;
        }
        let mut ids = Changes {
            registry: self.registry,
            len: 0,
        };
        let pools = self.registry.registrations(rg, self.rg, |id| ids.add(id))?;
        for step in 0..self.sg.wrapping_sub(sg) {
            let mut head = (self.registry.head)(sg.wrapping_add(step + 1));
            if head < 0 {
                return None;
            }
            while head != 0 {
                ids.add(head - 1);
                if ids.len >= LIMIT {
                    return None;
                }
                head = unsafe { (*self.rows.add(head as usize - 1)).next.assume_init() };
            }
        }
        Some((ids, pools))
    }
}

impl Registry {
    fn registrations(&self, old: u64, now: u64, mut add: impl FnMut(i32)) -> Option<bool> {
        let count = now.wrapping_sub(old);
        if count >= LIMIT as u64 {
            return None;
        }
        let mut pools = false;
        for step in 0..count {
            let (mut id, mut kind) = (0, 0);
            if (self.reg)(old.wrapping_add(step + 1), &mut id, &mut kind) == 0 {
                return None;
            }
            match kind {
                0 => add(id),
                2 => pools = true,
                _ => {}
            }
        }
        Some(pools)
    }
}

struct Changes<'a> {
    registry: &'a Registry,
    len: usize,
}

impl Changes<'_> {
    fn add(&mut self, id: i32) {
        self.append(slice::from_ref(&id));
    }

    fn append(&mut self, ids: &[i32]) {
        if ids.is_empty() {
            return;
        }
        let end = self.len + ids.len();
        // At the limit the patch is abandoned, even when all IDs coincide.
        if end < LIMIT {
            unsafe {
                let cap = &mut *self.registry.capacity;
                let data = &mut *self.registry.delta;
                if end > *cap {
                    *cap = end.next_power_of_two().max(128);
                    resize(data, *cap);
                }
                ptr::copy_nonoverlapping(ids.as_ptr(), data.add(self.len), ids.len());
            }
        }
        self.len = end;
    }

    fn values(&self) -> Option<&[i32]> {
        (self.len < LIMIT).then(|| unsafe { prefix(*self.registry.delta, self.len as i32) })
    }
}

unsafe fn prefix<'a>(p: *const i32, n: i32) -> &'a [i32] {
    if n <= 0 {
        &[]
    } else {
        unsafe { slice::from_raw_parts(p, n as usize) }
    }
}

#[repr(C)]
#[derive(Default)]
struct Ids {
    ptr: *mut i32,
    n: i32,
    cap: i32,
}

impl Ids {
    fn values(&self) -> &[i32] {
        unsafe { prefix(self.ptr, self.n) }
    }

    fn push(&mut self, id: i32) {
        self.extend(slice::from_ref(&id));
    }

    fn extend(&mut self, ids: &[i32]) {
        if ids.is_empty() {
            return;
        }
        let n = self.n as usize;
        let end = n + ids.len();
        unsafe {
            if end > self.cap as usize {
                let cap = end.next_power_of_two().max(32);
                resize(&mut self.ptr, cap);
                self.cap = cap as i32;
            }
            ptr::copy_nonoverlapping(ids.as_ptr(), self.ptr.add(n), ids.len());
        }
        self.n = end as i32;
    }
}

#[repr(C)]
struct Entry {
    valid: i32,
    dtt: i32,
    dpf: i32,
    atom: i32,
    base: i32,
    rg: u64,
    sg: u64,
    writes: u64,
    sparse: u64,
    pairs: u64,
    aliases: Ids,
}

#[repr(C)]
struct Prepare<'a> {
    writes: u64,
    sparse: u64,
    pairs: u64,
    lazy: i32,
    latched: i32,
    entries: &'a mut [Entry; SLOTS],
    next: &'a mut u32,
    inspect: extern "C" fn(i32, Binding, i32) -> i32,
    prepare: Ids,
    upgrade: Ids,
}

const CHECK_WRITE: i32 = 1;
const CHECK_SPARSE: i32 = 2;
const CHECK_LAZY: i32 = 4;
const CHECK_ALIAS: i32 = 8;
const CHECK_CHANGED: i32 = 16;

impl Prepare<'_> {
    fn scan(&mut self, query: &Query<'_>, slot: usize, ids: &[i32], mut mode: i32) {
        if (mode == 0 || mode & CHECK_CHANGED != 0) && self.pairs != 0 {
            mode |= CHECK_ALIAS;
        }
        let aliases = &mut self.entries[slot].aliases;
        for &id in ids {
            if !query.in_range(id) {
                continue;
            }
            match (self.inspect)(id, query.binding, mode) {
                1 => self.prepare.push(id),
                2 => self.upgrade.push(id),
                3 => {
                    self.prepare.push(id);
                    if !aliases.values().contains(&id) {
                        aliases.push(id);
                    }
                }
                _ => {}
            }
        }
    }

    fn incremental(&mut self, q: &Query<'_>, slot: usize) -> Option<()> {
        let entry = &self.entries[slot];
        if entry.pairs != self.pairs {
            return None;
        }
        let (mut changed, pools) = q.changes(entry.rg, entry.sg)?;
        let writes = entry.writes != self.writes;
        let sparse = entry.sparse != self.sparse;
        let index = (pools || writes || sparse).then(|| q.update(true));
        if pools {
            changed.append(unsafe { index?.lists[3].values() });
        }
        let delta = changed.values()?;
        self.prepare.extend(entry.aliases.values());
        if writes {
            self.scan(q, slot, unsafe { index?.lists[1].values() }, CHECK_WRITE);
        }
        if sparse {
            self.scan(q, slot, unsafe { index?.lists[2].values() }, CHECK_SPARSE);
        }
        self.scan(
            q,
            slot,
            delta,
            CHECK_CHANGED | if self.lazy != 0 { CHECK_LAZY } else { 0 },
        );
        Some(())
    }
}

// Return the cache slot to finish after the renderer has unlocked and
// resolved views. On a hit only compressed aliases need to be re-noted.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_image_prepare(q: &Query<'_>, p: &mut Prepare<'_>) -> i32 {
    let k = q.key;
    let found = p.entries.iter().position(|e| {
        e.valid != 0 && e.dtt == k.dtt && e.dpf == k.dpf && e.atom == k.atom && e.base == k.base
    });
    let slot = found.unwrap_or_else(|| next_slot(p.next));
    if found.is_some() {
        let e = &p.entries[slot];
        if e.rg >= q.need_rg
            && e.sg == q.sg
            && e.writes == p.writes
            && e.sparse == p.sparse
            && e.pairs == p.pairs
        {
            p.prepare.extend(e.aliases.values());
            return -1;
        }
    }
    if found.is_none() || p.incremental(q, slot).is_none() {
        let e = &mut p.entries[slot];
        e.valid = 1;
        e.dtt = k.dtt;
        e.dpf = k.dpf;
        e.atom = k.atom;
        e.base = k.base;
        e.aliases.n = 0;
        p.scan(q, slot, unsafe { q.update(true).lists[0].values() }, 0);
        if p.lazy != 0 && p.latched == 0 {
            p.scan(
                q,
                slot,
                unsafe { q.update(false).lists[0].values() },
                CHECK_LAZY,
            );
        }
    }
    slot as i32
}

fn next_slot(next: &mut u32) -> usize {
    let slot = *next as usize % SLOTS;
    *next = next.wrapping_add(1);
    slot
}

const DEAD: usize = 0;
const TRANSIENT: usize = 1;
const PACKAGED: usize = 2;
const SPARSE: usize = 3;
const SPARSE_FALLBACK: usize = 4;
const RETIRED: i32 = 4;
const HEAD: usize = 16;

#[repr(C)]
struct Table {
    key: Key,
    capacity: i32,
    rg: u64,
    sg: u64,
    sub: u64,
    trans_gen: u64,
    sync_sub: u64,
    dirty: u64,
    vgen: u64,
    sparse_writes: u64,
    overflow: u64,
    buffer: Buffer,
    gpu: u64,
    lists: [Ids; 5],
}

// No ARC-managed field is assigned by Rust. The callbacks retain a new
// buffer until the table walk succeeds and the caller installs it.
#[repr(C)]
struct Operations {
    covered: extern "C" fn(&Table, u64, u64) -> i32,
    retained: extern "C" fn(i32) -> i32,
    contents: extern "C" fn(&Table) -> *mut u8,
    allocate: extern "C" fn(Buffer, usize, i32, *const Table) -> *mut u8,
    sink: extern "C" fn(Binding, &mut u64) -> u64,
    walk: extern "C" fn(i32, i32),
    element: extern "C" fn(i32, Binding, &mut u64, *mut u32, &mut i32, &mut i32) -> i32,
    log: extern "C" fn(i32, u32, u64, u32),
    begin: extern "C" fn(i32),
    add: extern "C" fn(i32, &mut Ids, i32),
    mark: extern "C" fn(i32, i32),
    keep: extern "C" fn(i32, &mut Ids, &Ids),
}

#[repr(C)]
struct Walk<'a> {
    ops: &'a Operations,
    owner: Buffer,
    sub: u64,
    trans_gen: u64,
    dirty: u64,
    vgen: u64,
    sparse_writes: u64,
    capacity: i32,
    n: i32,
    metadata: i32,
    log_base: i32,
}

#[derive(Default)]
struct Hazards {
    stale: bool,
    reset: bool,
    packaged: bool,
    remap: bool,
    sparse: bool,
    fallback: bool,
}

impl Hazards {
    fn check(t: &Table, w: &Walk<'_>) -> Self {
        let remap = t.vgen != w.vgen || t.sparse_writes != w.sparse_writes;
        let covered = remap && (w.ops.covered)(t, w.vgen, w.sparse_writes) != 0;
        let n = t.lists[SPARSE].n;
        Self {
            stale: t.sub != 0 && t.sub != w.sub,
            reset: t.trans_gen != 0 && t.trans_gen != w.trans_gen,
            packaged: t.lists[PACKAGED].n != 0 && t.dirty != w.dirty,
            remap,
            sparse: remap && (n < 0 || (n > 0 && !covered)),
            fallback: remap && t.lists[SPARSE_FALLBACK].n != 0,
        }
    }

    fn uploads(&self) -> bool {
        self.packaged || self.sparse || self.fallback
    }

    fn stale(&self) -> bool {
        self.stale || self.reset
    }

    // Each stream must be appended in this order. A negative length
    // represents a discarded list and forces a full build if required.
    fn changes<'a>(&self, t: &Table, q: &'a Query<'_>) -> Option<(Changes<'a>, bool)> {
        let (mut ids, pools) = q.changes(t.rg, t.sg)?;
        for (list, needed) in t.lists.iter().zip([
            pools,
            self.stale,
            self.packaged || pools,
            self.sparse || pools,
            self.fallback || pools,
        ]) {
            if needed {
                if list.n < 0 {
                    return None;
                }
                ids.append(list.values());
            }
        }
        Some((ids, pools))
    }
}

// Per-walk lists use the renderer's shared stamp arrays. Keeping the old
// dead list by reference avoids scanning thousands of unaffected IDs.
#[derive(Default)]
struct Pending {
    lists: [Ids; 5],
    keep_dead: bool,
    keep_trans: bool,
    retired: bool,
}

impl Drop for Pending {
    fn drop(&mut self) {
        for list in &self.lists {
            unsafe { free(list.ptr.cast()) }
        }
    }
}

impl Pending {
    fn full(ops: &Operations) -> Self {
        for k in 0..5 {
            (ops.begin)(k);
        }
        Self::default()
    }

    fn patch(t: &Table, h: &Hazards, pools: bool, ops: &Operations) -> Self {
        let mut pending = Self {
            keep_dead: !pools,
            keep_trans: !h.stale && t.lists[TRANSIENT].n == 0,
            retired: t.trans_gen != 0,
            lists: Default::default(),
        };
        for k in [PACKAGED, SPARSE, SPARSE_FALLBACK] {
            (ops.begin)(k as i32);
        }
        if pools {
            (ops.begin)(DEAD as i32);
        }
        if !pending.keep_trans {
            (ops.begin)(TRANSIENT as i32);
            if !h.stale {
                let previous = &t.lists[TRANSIENT];
                if previous.n < 0 {
                    pending.lists[TRANSIENT].n = -1;
                } else {
                    for &id in previous.values() {
                        if (ops.retained)(id) != 0 {
                            (ops.add)(TRANSIENT as i32, &mut pending.lists[TRANSIENT], id);
                        }
                    }
                }
            }
        }
        if !h.packaged && !pools {
            (ops.keep)(
                PACKAGED as i32,
                &mut pending.lists[PACKAGED],
                &t.lists[PACKAGED],
            );
        }
        pending
    }

    #[inline]
    fn note(&mut self, t: &Table, ops: &Operations, id: i32, dead: bool, flags: i32) {
        if dead {
            if self.keep_dead {
                (ops.begin)(DEAD as i32);
                (ops.keep)(DEAD as i32, &mut self.lists[DEAD], &t.lists[DEAD]);
                self.keep_dead = false;
            }
            (ops.add)(DEAD as i32, &mut self.lists[DEAD], id);
        }
        if flags & 1 != 0 && self.keep_trans {
            (ops.begin)(TRANSIENT as i32);
            self.keep_trans = false;
        }
        self.retired |= flags & (1 | RETIRED) != 0;
        for (bit, k) in [
            (1, TRANSIENT),
            (2, PACKAGED),
            (8, SPARSE),
            (16, SPARSE_FALLBACK),
        ] {
            if flags & bit != 0 {
                (ops.add)(k as i32, &mut self.lists[k], id);
            }
        }
    }

    fn publish(mut self, t: &mut Table, q: &Query<'_>, w: &Walk<'_>) {
        for (k, list) in self.lists.iter_mut().enumerate() {
            if (k != DEAD || !self.keep_dead) && (k != TRANSIENT || !self.keep_trans) {
                mem::swap(list, &mut t.lists[k]);
            }
        }
        t.key = q.key;
        t.capacity = w.capacity;
        t.rg = q.rg;
        t.sg = q.sg;
        t.sub = if t.lists[TRANSIENT].n != 0 { w.sub } else { 0 };
        t.trans_gen = if self.retired { w.trans_gen } else { 0 };
        t.sync_sub = w.sub;
        t.dirty = w.dirty;
        t.vgen = w.vgen;
        t.sparse_writes = w.sparse_writes;
    }
}

const HIT: i32 = 0;
const KEPT: i32 = 1;
const PATCH: i32 = 2;
const BUILD: i32 = 3;
const RESIDENT: i32 = 4;
const FAILED: i32 = 5;

#[repr(C)]
#[derive(Default)]
struct ResultSlot {
    slot: i32,
    action: i32,
    sparse_stats: i32,
    candidates: i32,
    real: i32,
}

impl Walk<'_> {
    fn size(&self) -> usize {
        self.lead_offset()
            + if self.metadata != 0 {
                4 * (self.n as usize + 1)
            } else {
                0
            }
    }

    fn lead_offset(&self) -> usize {
        HEAD + 8 * (self.n as usize + 1)
    }

    fn index(&self, id: i32, base: i32) -> Option<usize> {
        let i = id.wrapping_sub(base) as u32;
        (i < self.n as u32).then_some(i as usize)
    }

    // Build and patch share the same element walk. On a patch, read from
    // the new table after the first write so duplicate IDs remain ordered.
    fn fill(
        &self,
        q: &Query<'_>,
        t: &Table,
        ids: &[i32],
        pending: &mut Pending,
        out: &mut ResultSlot,
        mut data: *mut u8,
    ) -> bool {
        let stale = t.sub != 0 && t.sub != self.sub;
        let ops = self.ops;
        let leads = self.metadata != 0;
        let log = self.log_base + out.slot;
        let patch = out.action != BUILD;
        // SAFETY: the Metal shared buffer contains n + 1 resource IDs
        // followed, for texture buffers only, by n + 1 coordinate biases.
        unsafe {
            let dummy = *data.add(HEAD).cast::<u64>().add(self.n as usize);
            for &id in ids {
                let Some(i) = self.index(id, q.key.base) else {
                    continue;
                };
                let (mut rid, mut lead, mut flags, mut dead) = (0, 0, 0, 0);
                let bias = if leads {
                    &raw mut lead
                } else {
                    ptr::null_mut()
                };
                let found = (ops.element)(id, q.binding, &mut rid, bias, &mut flags, &mut dead);
                if found == 0 {
                    rid = dummy;
                    lead = 0;
                }
                pending.note(t, ops, id, dead != 0, flags);
                if patch {
                    let same = *data.add(HEAD).cast::<u64>().add(i) == rid
                        && (!leads || *data.add(self.lead_offset()).cast::<u32>().add(i) == lead);
                    // A retired transient view from an earlier submission
                    // must fork its table even if the GPU ID was reused.
                    if same && !(stale && flags & 1 != 0) {
                        continue;
                    }
                    if out.action == KEPT {
                        data = (ops.allocate)(self.owner, 0, out.slot, t);
                        if data.is_null() {
                            return false;
                        }
                        out.action = PATCH;
                    }
                }
                data.add(HEAD).cast::<u64>().add(i).write(rid);
                if leads {
                    data.add(self.lead_offset())
                        .cast::<u32>()
                        .add(i)
                        .write(lead);
                }
                if patch {
                    (ops.log)(log, i as u32, rid, lead);
                } else {
                    out.real += found;
                }
            }
        }
        true
    }

    fn patch(&self, q: &Query<'_>, t: &mut Table, h: &Hazards, out: &mut ResultSlot) -> Option<()> {
        if h.reset || t.capacity != self.capacity {
            return None;
        }
        let old = (self.ops.contents)(t);
        if unsafe { old.cast::<u32>().read() } != self.n as u32 {
            return None;
        }
        let (changes, pools) = h.changes(t, q)?;
        let ids = changes.values()?;
        let mut pending = Pending::patch(t, h, pools, self.ops);
        out.action = KEPT;
        (self.ops.walk)(1, i32::from(q.key.rw != 0 || q.key.atom != 0));
        let ok = self.fill(q, t, ids, &mut pending, out, old);
        (self.ops.walk)(0, 0);
        if !ok {
            return None;
        }
        for &id in ids {
            if self.index(id, q.key.base).is_some() {
                (self.ops.mark)(SPARSE as i32, id);
                (self.ops.mark)(SPARSE_FALLBACK as i32, id);
            }
        }
        for (k, changed) in [(SPARSE, h.sparse), (SPARSE_FALLBACK, h.fallback)] {
            if !changed && !pools {
                (self.ops.keep)(k as i32, &mut pending.lists[k], &t.lists[k]);
            }
        }
        if h.remap && t.lists[SPARSE].n > 0 {
            out.sparse_stats = if h.sparse { -1 } else { i32::from(!pools) };
        }
        pending.publish(t, q, self);
        Some(())
    }

    fn build(&self, q: &Query<'_>, t: &mut Table, data: *mut u8, out: &mut ResultSlot) {
        let ids = unsafe { q.update(false).lists[0].values() };
        let mut seen = 0;
        let dummy = (self.ops.sink)(q.binding, &mut seen);
        let len = self.n as usize + 1;
        let bias = if self.metadata != 0 {
            self.lead_offset()
        } else {
            0
        };
        unsafe {
            data.cast::<u32>().write(self.n as u32);
            data.add(4).cast::<u32>().write(bias as u32);
            data.add(8).cast::<u64>().write(seen);
            if bias != 0 {
                data.add(bias).write_bytes(0, 4 * len);
            }
            slice::from_raw_parts_mut(data.add(HEAD).cast::<mem::MaybeUninit<u64>>(), len)
                .fill(mem::MaybeUninit::new(dummy));
        }
        let mut pending = Pending::full(self.ops);
        out.action = BUILD;
        out.candidates = ids.len() as i32;
        (self.ops.walk)(1, i32::from(q.key.rw != 0 || q.key.atom != 0));
        self.fill(q, t, ids, &mut pending, out, data);
        (self.ops.walk)(0, 0);
        pending.publish(t, q, self);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_image_gpu(
    q: &Query<'_>,
    w: &Walk<'_>,
    tables: &mut [Table; SLOTS],
    next: &mut u32,
) -> ResultSlot {
    let mut out = ResultSlot::default();
    let found = tables.iter().position(|t| {
        !t.buffer.is_null()
            && t.key.dtt == q.key.dtt
            && t.key.dpf == q.key.dpf
            && t.key.rw == q.key.rw
            && t.key.atom == q.key.atom
            && t.key.base == q.key.base
    });
    let mut resident = false;
    if let Some(slot) = found {
        out.slot = slot as i32;
        let t = &mut tables[slot];
        let h = Hazards::check(t, w);
        if t.rg >= q.need_rg && t.sg == q.sg && !h.stale() && !h.uploads() {
            if h.remap && t.lists[SPARSE].n > 0 {
                out.sparse_stats = 1;
                t.vgen = w.vgen;
                t.sparse_writes = w.sparse_writes;
            }
            t.sync_sub = w.sub;
            out.action = HIT;
            return out;
        }
        // The sparse note ring can advance during the fast-path check.
        let h = Hazards::check(t, w);
        if w.patch(q, t, &h, &mut out).is_some() {
            return out;
        }
        out.sparse_stats = -i32::from(h.sparse);
        resident =
            !h.stale() && (t.sync_sub == w.sub || (t.rg == q.rg && t.sg == q.sg && !h.uploads()));
    }
    let data = (w.ops.allocate)(w.owner, w.size(), -1, ptr::null());
    if data.is_null() {
        out.action = if resident { RESIDENT } else { FAILED };
        return out;
    }
    let slot = found.unwrap_or_else(|| next_slot(next));
    out.slot = slot as i32;
    w.build(q, &mut tables[slot], data, &mut out);
    out
}

const _: () = {
    assert!(size_of::<Ids>() == 16 && size_of::<Entry>() == 80);
    assert!(size_of::<Table>() == 192 && mem::offset_of!(Table, lists) == 112);
    assert!(size_of::<Prepare<'_>>() == 88 && size_of::<Walk<'_>>() == 72);
    assert!(size_of::<Query<'_>>() == 80 && size_of::<ResultSlot>() == 20);
};
// Opaque bytes can include padding and uninitialized storage for unused
// views. Read only fields selected by the same validity bits as the host.
type Opaque<const N: usize> = [mem::MaybeUninit<u8>; N];

#[repr(C)]
struct Descriptor {
    ok: i32,
    package: Opaque<4>,
    view: mem::MaybeUninit<*const c_void>,
    cached: Opaque<72>,
    magic: Opaque<4>,
    target: mem::MaybeUninit<i32>,
    format: mem::MaybeUninit<i32>,
    flags: mem::MaybeUninit<i32>,
    samples: mem::MaybeUninit<i32>,
    dimensions: Opaque<24>,
    has_layout: mem::MaybeUninit<u8>,
    layout: Opaque<51>,
    pool: mem::MaybeUninit<*const c_void>,
    placement: Opaque<24>,
    overrides: mem::MaybeUninit<u8>,
    view_target: mem::MaybeUninit<u8>,
    levels: Opaque<2>,
    view_format: mem::MaybeUninit<u16>,
    layers: Opaque<10>,
    has_view: mem::MaybeUninit<i32>,
    aliases: Opaque<256>,
    next: mem::MaybeUninit<i32>,
    links: Opaque<8>,
    retired: mem::MaybeUninit<i32>,
    gone: mem::MaybeUninit<i32>,
    transient: mem::MaybeUninit<u64>,
    tail: Opaque<80>,
}

#[repr(C)]
struct Bind {
    kind: u8,
    rw: u8,
    dtt: u8,
    dpf: u8,
    reserved: Opaque<12>,
    atom: u8,
    tail: Opaque<11>,
}

#[repr(C)]
struct Policy {
    live: extern "C" fn(*const c_void) -> i32,
    stored: extern "C" fn(*const c_void) -> i32,
    sparse: extern "C" fn(*const c_void) -> i32,
    format: extern "C" fn(i32, &mut u32, *mut u8) -> i32,
    writable: extern "C" fn(usize, i32) -> i32,
    atomic: extern "C" fn(i32, i32) -> usize,
    bytes: extern "C" fn(usize) -> usize,
    rgb: extern "C" fn(i32) -> i32,
    class: extern "C" fn(usize) -> i32,
}

const BUFFER: i32 = 10;
const IMAGE: i32 = 4;
const VIDEO: i32 = 2;

impl Descriptor {
    fn texture(&self) -> *const c_void {
        ptr::from_ref(self)
            .cast::<u8>()
            .wrapping_add(mem::offset_of!(Descriptor, magic))
            .cast()
    }

    fn active(&self) -> bool {
        self.ok != 0 && unsafe { self.gone.assume_init() == 0 }
    }

    fn classify(&self, policy: &Policy, mode: i32, prior: u8) -> u8 {
        if !self.active() {
            return 0;
        }
        // The caller owns the descriptor lock, and the texture is a
        // complete snapshot for every valid, non-finalized registration.
        unsafe {
            if mode <= 0 && self.flags.assume_init() & IMAGE == 0 {
                return 0;
            }
            if mode >= 0 {
                return 1;
            }
            let mut flags = 1;
            let pool = self.pool.assume_init();
            if !pool.is_null() {
                if prior & 2 == 0 && pool.cast::<u32>().add(1).read() & 0x201 == 0 {
                    flags |= 2;
                }
                if prior & 4 == 0
                    && self.target.assume_init() != BUFFER
                    && (policy.sparse)(pool) != 0
                {
                    flags |= 4;
                }
            }
            if prior & 8 == 0 && (policy.live)(self.texture()) == 0 {
                flags |= 8;
            }
            flags
        }
    }

    // Metal's 2D, 2D-array, cube and cube-array forms bridge by layer.
    // Compressed-alias tracking, however, requires the exact native class.
    fn matches(&self, b: &Bind, policy: &Policy, ounce: bool, alias_base: i32) -> i32 {
        let alias = alias_base >= 0;
        if (alias && b.atom != 0) || (!alias && !self.active()) {
            return 0;
        }
        unsafe {
            let target = self.target.assume_init();
            let overrides = if self.has_view.assume_init() != 0 {
                self.overrides.assume_init()
            } else {
                0
            };
            let effective = if overrides & 8 != 0 {
                i32::from(self.view_target.assume_init())
            } else {
                target
            };
            let have = match effective {
                2 => 7,
                3 | 4 => 3,
                5 => 4,
                6 => 8,
                8 => 5,
                9 => 6,
                BUFFER => 9,
                _ => 2,
            };
            let layered = |tt| matches!(tt, 2 | 3 | 5 | 6);
            if have != b.dtt && (alias || !layered(have) || !layered(b.dtt)) {
                return 0;
            }
            if alias && alias_base != 0 {
                return 1;
            }
            let fmt = self.format.assume_init();
            if !alias {
                if self.view.assume_init().is_null() && (policy.live)(self.texture()) == 0 {
                    return -1;
                }
                let flags = self.flags.assume_init();
                let explicit = flags & IMAGE != 0;
                let plain = !matches!(fmt, 0x31..=0x36 | 0x41..=0x50 | 0x79..=0x94);
                let single = self.samples.assume_init() <= 1 && flags & VIDEO == 0;
                if b.atom == 0 {
                    if !plain || (!explicit && (!ounce || !single)) {
                        return 0;
                    }
                    if b.rw == 0 {
                        return 1;
                    }
                } else if !explicit
                    && (!single
                        || !plain
                        || self.has_layout.assume_init() != 0
                        || (policy.stored)(self.texture()) != 0)
                {
                    return 0;
                }
            }
            let mut base = 0;
            if (policy.format)(fmt, &mut base, ptr::null_mut()) == 0 {
                return 0;
            }
            if !alias && b.atom == 0 {
                return (policy.writable)(base as usize, target);
            }
            let mut view = 0;
            if overrides & 4 != 0
                && (policy.format)(
                    i32::from(self.view_format.assume_init()),
                    &mut view,
                    ptr::null_mut(),
                ) == 0
            {
                return 0;
            }
            let pf = if view == 0 { base } else { view } as usize;
            if alias {
                return i32::from((policy.class)(pf) == i32::from(b.dpf));
            }
            let apf = (policy.atomic)(i32::from(b.dpf), i32::from(b.atom));
            if apf == 0 {
                return 0;
            }
            if target != BUFFER {
                return i32::from(pf == apf);
            }
            let width = (policy.bytes)(apf);
            i32::from(
                (policy.rgb)(fmt) == 0
                    && (policy.bytes)(pf) == width
                    && (policy.bytes)(base as usize) == width,
            )
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_image_match(
    r: &Descriptor,
    b: &Bind,
    p: &Policy,
    ounce: i32,
    alias_base: i32,
) -> i32 {
    r.matches(b, p, ounce != 0, alias_base)
}

const _: () = {
    assert!(size_of::<Descriptor>() == 600 && mem::offset_of!(Descriptor, magic) == 88);
    assert!(
        mem::offset_of!(Descriptor, pool) == 184 && mem::offset_of!(Descriptor, overrides) == 216
    );
    assert!(mem::offset_of!(Descriptor, next) == 492 && mem::offset_of!(Descriptor, gone) == 508);
    assert!(size_of::<Bind>() == 28 && mem::offset_of!(Bind, atom) == 16);
};
