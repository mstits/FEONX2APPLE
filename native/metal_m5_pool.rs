// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Sampled bindless tables. A command already encoded can still read any
//! handed-out buffer, even if its descriptor changed in the same submission.
//! Keep the old table alive until the first changed entry actually needs a
//! fork. The renderer holds g_rmu through all calls and owns the Metal objects.
use crate::layout::{TexDesc, TexLayout};
use core::{
    ffi::c_void,
    mem::{MaybeUninit, offset_of},
    ptr,
    sync::atomic::{AtomicU64, Ordering},
};
type Obj = *mut c_void;
const SLOTS: usize = 24;
const MAX_IDS: usize = 32768;
const WORDS: usize = 32768;
const HEAD: usize = 16;
const BUFFER: i32 = 9;
const TARGET_BUFFER: i32 = 10;
const REQUEST_BUDGET: u64 = 128 << 20;

#[repr(C)]
struct Texture {
    magic: u32,
    desc: TexDesc,
    has_layout: u8,
    flags: [MaybeUninit<u8>; 3],
    layout: TexLayout,
    memory: Obj,
    pool: Obj,
    extra: [MaybeUninit<u8>; 16],
    serial: u64,
}
#[repr(C)]
struct Registration {
    ok: i32,
    package: i32,
    view: Obj,
    previous: [MaybeUninit<u8>; 16],
    rid: u64,
    cache: [MaybeUninit<u8>; 36],
    used: u32,
    tail: [MaybeUninit<u8>; 8],
    texture: Texture,
    view_flags: u8,
    target: u8,
    base_level: u8,
    levels: u8,
    view_format: u16,
    min_layer: u16,
    layers: u16,
    view_tail: [MaybeUninit<u8>; 6],
    has_view: i32,
    stamps: [MaybeUninit<u8>; 28],
    alternate: [Obj; 5],
    origins: [Obj; 5],
    alternates: [u64; 5],
    views: [MaybeUninit<u8>; 108],
    next: i32,
    links: [MaybeUninit<u8>; 8],
    retired: i32,
    gone: i32,
    transient_sub: u64,
    tt1: u8,
    sparse: u8,
    evicted: u8,
    indices: [MaybeUninit<u8>; 5],
    stand: Obj,
    stand_rid: u64,
    stand_sum: u64,
    registered: u64,
    stand_tt1: u8,
    stand_no: u8,
    rest: [MaybeUninit<u8>; 38],
}
impl Registration {
    fn target(&self) -> i32 {
        if self.has_view != 0 && self.view_flags & 8 != 0 {
            self.target.into()
        } else {
            self.texture.desc.target
        }
    }
    fn transient(&self, sub: u64) -> bool {
        self.ok != 0
            && self.gone == 0
            && self.retired != 0
            && !self.view.is_null()
            && self.transient_sub == sub
    }
    fn matching(&self, rid: u64) -> Obj {
        if self.ok == 0 || self.gone != 0 {
            return ptr::null_mut();
        }
        if !self.view.is_null() && self.rid == rid {
            return self.view;
        }
        if !self.stand.is_null() && self.stand_rid == rid {
            return self.stand;
        }
        for i in 0..5 {
            if !self.alternate[i].is_null() && self.alternates[i] == rid {
                return self.alternate[i];
            }
        }
        ptr::null_mut()
    }
}
#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Ids {
    v: *mut i32,
    n: i32,
    cap: i32,
}
#[repr(C)]
#[derive(Default)]
struct Marks {
    stamp: *mut u32,
    cap: i32,
    epoch: u32,
}
#[repr(C)]
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Key {
    sampler: i32,
    kind: i32,
    format: i32,
    base: i32,
}
impl Key {
    fn buffer(self) -> bool {
        self.sampler == 0 && self.kind == BUFFER
    }
    fn len(self, registered: i32, capacity: i32) -> i32 {
        let mut cap = capacity.saturating_sub(self.base).max(0);
        if self.sampler == 0 {
            let max = (WORDS * 32 - 1) as i32 - self.base;
            cap = if cap > 0 { cap.min(max) } else { max };
        }
        unsafe { feo_pool_len(registered.saturating_sub(self.base), cap) }
    }
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Snapshot {
    buffer: Obj,
    gpu: u64,
    reg: u64,
    serial: u64,
    frame: u64,
    sub: u64,
    trans_gen: u64,
    sync: u64,
    key: Key,
    left: i32,
    required: i32,
    dead: Ids,
    trans: Ids,
    over: i32,
    handed: u8,
}
#[repr(C)]
#[derive(Default)]
struct Stats {
    builds: u64,
    ms: f64,
    why: [u64; 5],
    patched: u64,
    kept: u64,
    rejected: [u64; 6],
    pools: u64,
    submissions: u64,
    timed_sub: u64,
    elapsed: f64,
    pending: *mut i32,
    capacity: usize,
}
#[repr(C)]
struct Registry {
    regs: *mut Registration,
    total: i32,
    registered: i32,
    capacity: i32,
    sub: u64,
    trans_gen: u64,
    reg: u64,
    serial: u64,
    required: u64,
}
impl Registry {
    fn lookup(&self, id: i32) -> Option<*mut Registration> {
        if id < 0 || id >= self.total {
            None
        } else {
            Some(unsafe { self.regs.add(id as usize) })
        }
    }
}
#[repr(C)]
struct Host {
    snapshots: *mut Snapshot,
    next: *mut u32,
    marks: *mut Marks,
    stats: *mut Stats,
    frame: *const AtomicU64,
    spent: *mut u64,
    requested: *mut u64,
    over: *const i32,
    seen: *const u32,
    typed: *const u32,
    res_check: *const i32,
    trans_gen: *const u64,
    reg_read: unsafe extern "C-unwind" fn(u64, *mut i32, *mut i32) -> i32,
    note_at: unsafe extern "C-unwind" fn(u64, *mut u64) -> i32,
    head: unsafe extern "C-unwind" fn(u64) -> i32,
    budget_full: unsafe extern "C-unwind" fn() -> i32,
    stand_on: unsafe extern "C-unwind" fn() -> i32,
    room: unsafe extern "C-unwind" fn() -> u64,
    limit: unsafe extern "C-unwind" fn(i32, i32) -> u64,
    bitmap: unsafe extern "C-unwind" fn(i32) -> u64,
    log: unsafe extern "C-unwind" fn(i32, u32, u64, u32),
    live: unsafe extern "C-unwind" fn(*const Texture) -> i32,
    made: unsafe extern "C-unwind" fn(*const Texture) -> i32,
    storage: unsafe extern "C-unwind" fn(*const Texture) -> i32,
    sparse: unsafe extern "C-unwind" fn(Obj) -> i32,
    unmapped: unsafe extern "C-unwind" fn(u64) -> i32,
    probe: unsafe extern "C-unwind" fn(*const Texture, i32, i32, i32, *mut i32, *mut i32, *mut i32),
    eager: unsafe extern "C-unwind" fn(*const Registration, i32) -> i32,
    deferred: unsafe extern "C-unwind" fn(*const Registration, i32, i32, *mut u32) -> u64,
    type_note: unsafe extern "C-unwind" fn(i32, i32, i32),
    sampled: unsafe extern "C-unwind" fn(i32),
    stands: *mut Stands,
    make: unsafe extern "C-unwind" fn(i32) -> i32,
}
const _: () = {
    assert!(size_of::<Texture>() == 128 && size_of::<Registration>() == 600);
    assert!(
        offset_of!(Registration, next) == 492
            && offset_of!(Registration, stand) == 528
            && offset_of!(Registration, alternate) == 264
    );
    assert!(
        size_of::<Snapshot>() == 128
            && offset_of!(Snapshot, dead) == 88
            && offset_of!(Snapshot, handed) == 124
    );
    assert!(size_of::<Stats>() == 168 && size_of::<Registry>() == 64);
};

unsafe extern "C" {
    fn free(p: Obj);
    fn mach_absolute_time() -> u64;
    fn feo_pool_len(need: i32, cap: i32) -> i32;
    fn feo_ids_push(list: *mut Ids, id: i32);
    fn feo_ids_begin(m: *mut Marks);
    fn feo_ids_add(m: *mut Marks, l: *mut Ids, id: i32);
    fn feo_ids_keep(m: *mut Marks, l: *mut Ids, prior: *const Ids);
    fn feo_ids_patch(
        m: *mut Marks,
        ptr: *mut *mut i32,
        n: *mut usize,
        cap: *mut usize,
        id: i32,
        base: i32,
        len: i32,
        sampler: i32,
    );
}
#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Allocation {
    object: Obj,
    data: *mut u8,
    position: u64,
}
unsafe extern "C-unwind" {
    static feo_m5_pool_host: Host;
    fn feo_m5_pool_contents(buffer: Obj) -> *mut u8;
    fn feo_m5_pool_allocate(k: i32, bytes: usize) -> Allocation;
    fn feo_m5_pool_publish(k: i32, token: Allocation, n: i32, metadata: i32);
    fn feo_m5_pool_dummy(key: Key) -> u64;
    fn feo_m5_pool_sampler(id: i32, dummy: u64) -> u64;
    fn feo_m5_pool_pair(t: *const Texture) -> i32;
    fn feo_m5_pool_texture(id: i32, view: *mut Obj, kind: *mut u8, scan: i32) -> u64;
    fn feo_m5_pool_fit(id: i32, view: Obj, kind: i32) -> u64;
    fn feo_m5_pool_buffer(id: i32, view: Obj, format: i32, rid: *mut u64, lead: *mut u32) -> Obj;
    fn feo_m5_pool_checked(id: i32, view: Obj, rect: i32);
    fn feo_m5_pool_missing(k: i32, id: i32, rid: u64, view: Obj);
    fn feo_m5_pool_report(key: Key, n: i32, real: i32, gone: i32, left: i32, start: u64) -> f64;
}
#[derive(Clone, Copy)]
struct Table {
    data: *mut u8,
    n: usize,
    buffer: bool,
}
impl Table {
    fn bytes(n: usize, buffer: bool) -> usize {
        HEAD + (n + 1) * if buffer { 12 } else { 8 }
    }
    unsafe fn open(p: &Snapshot) -> Self {
        unsafe {
            let data = feo_m5_pool_contents(p.buffer);
            Self {
                data,
                n: *data.cast::<u32>() as usize,
                buffer: p.key.buffer(),
            }
        }
    }
    unsafe fn init(&self, seen: Option<u64>) {
        unsafe {
            self.data.cast::<u32>().write(self.n as u32);
            let bias = if self.buffer {
                HEAD + 8 * (self.n + 1)
            } else {
                0
            };
            self.data.add(4).cast::<u32>().write(bias as u32);
            if let Some(addr) = seen {
                self.data.add(8).cast::<u64>().write(addr)
            }
            if self.buffer {
                self.data.add(bias).write_bytes(0xff, 4 * (self.n + 1))
            }
        }
    }
    unsafe fn entry(&self, at: usize) -> *mut u64 {
        unsafe { self.data.add(HEAD).cast::<u64>().add(at) }
    }
    unsafe fn lead(&self, at: usize) -> *mut u32 {
        unsafe { self.entry(self.n + 1).cast::<u32>().add(at) }
    }
    unsafe fn same(&self, at: usize, rid: u64, lead: u32) -> bool {
        unsafe { *self.entry(at) == rid && (!self.buffer || *self.lead(at) == lead) }
    }
    unsafe fn write(&self, at: usize, rid: u64, lead: u32) {
        unsafe {
            self.entry(at).write(rid);
            if self.buffer {
                self.lead(at).write(lead)
            }
        }
    }
}
impl Host {
    fn frame(&self) -> u64 {
        unsafe { (*self.frame).load(Ordering::SeqCst) }
    }
    fn seen(&self, id: i32, tt: Option<i32>) -> bool {
        if id as usize >= WORDS * 32 {
            return false;
        }
        let i = id as usize;
        let words = match tt {
            Some(k @ 0..=9) => {
                let section = match k {
                    2 => 0,
                    0 => 2,
                    _ => k as usize,
                };
                unsafe { self.typed.add(section * WORDS) }
            }
            _ => self.seen,
        };
        unsafe { *words.add(i / 32) & (1 << (i & 31)) != 0 }
    }
    fn can_fit(&self, id: i32, from: i32, to: i32) -> bool {
        matches!(from, 2 | 3 | 5 | 6)
            && matches!(to, 2 | 3 | 5 | 6)
            && from != to
            && self.seen(id, Some(to))
    }
}
const TOO_MANY: usize = 0;
const TOO_MANY_DEAD: usize = 1;
const RESIZED: usize = 2;
const MISSING_NOTE: usize = 3;
const TOO_MANY_TRANSIENT: usize = 4;
const ALLOCATION: usize = 5;
#[derive(Default)]
struct Counts {
    real: i32,
    gone: i32,
    left: i32,
    required: i32,
}
#[derive(Default)]
struct Entry {
    rid: u64,
    lead: u32,
    dead: bool,
    transient: u8,
}
struct Walk<'a> {
    host: &'a Host,
    registry: &'a Registry,
    key: Key,
}
impl Walk<'_> {
    // Read all available change notes before touching the old snapshot. A
    // registration ring slot can be overwritten by a concurrent pool writer.
    unsafe fn changes(&self, p: &Snapshot, n: i32, new_sub: bool) -> Result<(usize, bool), usize> {
        let h = self.host;
        let r = self.registry;
        if r.reg.wrapping_sub(p.reg) >= MAX_IDS as u64
            || r.serial.wrapping_sub(p.serial) >= MAX_IDS as u64
        {
            return Err(TOO_MANY);
        }
        if unsafe { Table::open(p) }.n != n as usize {
            return Err(RESIZED);
        }
        unsafe {
            let marks = h.marks.add(5);
            feo_ids_begin(marks);
            let mut count = 0;
            let mut pools = false;
            let add = |id, count: &mut usize| {
                feo_ids_patch(
                    marks,
                    &raw mut (*h.stats).pending,
                    count,
                    &raw mut (*h.stats).capacity,
                    id,
                    self.key.base,
                    n,
                    self.key.sampler,
                )
            };
            for step in 1..=r.reg.wrapping_sub(p.reg) {
                let (mut id, mut kind) = (0, 0);
                if (h.reg_read)(p.reg.wrapping_add(step), &mut id, &mut kind) == 0 {
                    return Err(MISSING_NOTE);
                }
                if kind == 2 {
                    pools = self.key.sampler == 0
                } else if kind == i32::from(self.key.sampler != 0) {
                    add(id, &mut count)
                }
            }
            for step in 1..=r.serial.wrapping_sub(p.serial) {
                let mut serial = 0;
                if (h.note_at)(p.serial.wrapping_add(step), &mut serial) == 0 {
                    return Err(MISSING_NOTE);
                }
                if serial == 0 {
                    continue;
                }
                let mut next = (h.head)(serial);
                while next != 0 && count < MAX_IDS {
                    add(next - 1, &mut count);
                    next = (*r.regs.add((next - 1) as usize)).next;
                }
            }
            for (needed, list, err) in [
                (pools, p.dead, TOO_MANY_DEAD),
                (new_sub, p.trans, TOO_MANY_TRANSIENT),
            ] {
                if needed {
                    if list.n < 0 {
                        return Err(err);
                    }
                    for i in 0..list.n {
                        add(*list.v.add(i as usize), &mut count)
                    }
                }
            }
            if count >= MAX_IDS {
                return Err(TOO_MANY);
            }
            Ok((count, pools))
        }
    }

    unsafe fn patch(&self, k: usize, old: Snapshot, n: i32, new_sub: bool) -> Result<(), usize> {
        let h = self.host;
        let r = self.registry;
        unsafe {
            let (count, pools) = self.changes(&old, n, new_sub)?;
            let ids = (*h.stats).pending;
            let p = h.snapshots.add(k);
            let mut table = Table::open(&old);
            let dummy = *table.entry(n as usize);
            let room = if self.key.sampler == 0 {
                (h.room)()
            } else {
                u64::MAX
            };
            let start = *h.spent;
            let (mut dead, mut trans) = (Ids::default(), Ids::default());
            let mut keep_dead = !pools;
            let mut keep_trans = !new_sub && old.trans.n == 0;
            let dm = h.marks;
            let tm = h.marks.add(1);
            if !keep_dead {
                feo_ids_begin(dm)
            }
            if !keep_trans {
                feo_ids_begin(tm);
                if !new_sub {
                    if old.trans.n < 0 {
                        trans.n = -1
                    }
                    for i in 0..old.trans.n {
                        let id = *old.trans.v.add(i as usize);
                        if r.lookup(id).is_some_and(|v| (*v).transient(r.sub)) {
                            feo_ids_add(tm, &mut trans, id)
                        }
                    }
                }
            }
            let mut retired = old.trans_gen != 0;
            let mut counts = Counts::default();
            let mut changed = false;
            let mut token = Allocation::default();
            for index in 0..count {
                let id = *ids.add(index);
                let at = (id - self.key.base) as usize;
                let limit = room.saturating_sub((*h.spent).wrapping_sub(start));
                let item = self.entry(id, limit, &mut counts);
                if item.dead {
                    if keep_dead {
                        feo_ids_begin(dm);
                        feo_ids_keep(dm, &mut dead, &old.dead);
                        keep_dead = false;
                    }
                    feo_ids_add(dm, &mut dead, id);
                }
                if item.transient == 1 {
                    if keep_trans {
                        feo_ids_begin(tm);
                        keep_trans = false
                    }
                    feo_ids_add(tm, &mut trans, id);
                }
                retired |= item.transient != 0;
                let (rid, lead) = if item.rid == 0 {
                    (dummy, u32::MAX)
                } else {
                    (item.rid, item.lead)
                };
                if table.same(at, rid, lead) {
                    continue;
                }
                if !changed && old.handed != 0 {
                    let copy = feo_m5_pool_allocate(k as i32, 0);
                    if copy.object.is_null() {
                        free(dead.v.cast());
                        free(trans.v.cast());
                        return Err(ALLOCATION);
                    }
                    table.data = copy.data;
                    token = copy;
                }
                changed = true;
                table.write(at, rid, lead);
                (h.log)(k as i32, at as u32, rid, lead);
            }
            (*h.stats).pools += u64::from(pools);
            (*h.stats).submissions += u64::from(new_sub);
            if !keep_dead {
                free(old.dead.v.cast());
                (*p).dead = dead
            }
            if !keep_trans {
                free(old.trans.v.cast());
                (*p).trans = trans
            }
            (*p).reg = r.reg;
            (*p).serial = r.serial;
            (*p).sub = if (*p).trans.n != 0 { r.sub } else { 0 };
            (*p).trans_gen = if retired { *h.trans_gen } else { 0 };
            (*p).sync = r.sub;
            if counts.left != 0 {
                (*p).left = old.left.wrapping_add(counts.left);
                (*p).required = old.required.wrapping_add(counts.required);
                (*p).frame = h.frame();
            }
            if changed {
                feo_m5_pool_publish(k as i32, token, -1, 0);
                (*h.stats).patched += 1
            } else {
                (*h.stats).kept += 1
            }
            (*p).handed = 1;
        }
        Ok(())
    }

    unsafe fn gpu(&self) -> i32 {
        let h = self.host;
        let r = self.registry;
        unsafe {
            let mut matched = None;
            let mut empty = None;
            for i in 0..SLOTS {
                let q = &*h.snapshots.add(i);
                if q.buffer.is_null() {
                    if empty.is_none() {
                        empty = Some(i)
                    }
                } else if q.key == self.key {
                    matched = Some(i);
                    break;
                }
            }
            let mut safe = false;
            let mut why = 0;
            let n;
            if let Some(i) = matched {
                let p = h.snapshots.add(i);
                let new_sub = (*p).sub != 0 && (*p).sub != r.sub;
                let reset = (*p).trans_gen != 0 && (*p).trans_gen != r.trans_gen;
                let stale = new_sub || reset;
                let resume = (*p).left != 0
                    && (*p).frame != h.frame()
                    && ((*p).required != 0
                        || (h.budget_full)() == 0
                        || ((*p).over == 0 && (h.stand_on)() != 0));
                if (*p).reg >= r.required && (*p).serial == r.serial && !stale && !resume {
                    (*p).sync = r.sub;
                    (*p).handed = 1;
                    return i as i32;
                }
                n = self.key.len(r.registered, r.capacity);
                if !resume && !reset {
                    match self.patch(i, *p, n, new_sub) {
                        Ok(()) => return i as i32,
                        Err(reason) => (*h.stats).rejected[reason] += 1,
                    }
                }
                safe = !stale
                    && ((*p).sync == r.sub || ((*p).reg == r.reg && (*p).serial == r.serial));
                why = if (*p).serial != r.serial {
                    2
                } else if (*p).reg != r.reg {
                    1
                } else if stale {
                    3
                } else {
                    4
                };
            } else {
                n = self.key.len(r.registered, r.capacity)
            }
            if (*h.stats).timed_sub != r.sub {
                (*h.stats).timed_sub = r.sub;
                (*h.stats).elapsed = 0.0;
            }
            if safe && !self.key.buffer() && (*h.stats).elapsed >= 2.0 {
                let i = matched.unwrap();
                let p = h.snapshots.add(i);
                (*p).sync = r.sub;
                (*p).handed = 1;
                return i as i32;
            }
            let start = mach_absolute_time();
            let allocation = feo_m5_pool_allocate(-1, Table::bytes(n as usize, self.key.buffer()));
            if allocation.object.is_null() {
                // Negative return values also carry the valid resident slot.
                return if safe {
                    -2 - matched.unwrap() as i32
                } else {
                    -1
                };
            }
            (*h.stats).why[why] += 1;
            let k = matched.or(empty).unwrap_or_else(|| {
                let next = *h.next;
                *h.next = next.wrapping_add(1);
                next as usize % SLOTS
            });
            self.rebuild(k, n, allocation, start);
            k as i32
        }
    }

    unsafe fn rebuild(&self, k: usize, n: i32, allocation: Allocation, start: u64) {
        let h = self.host;
        let r = self.registry;
        let key = self.key;
        let sampler = key.sampler != 0;
        let table = Table {
            data: allocation.data,
            n: n as usize,
            buffer: key.buffer(),
        };
        unsafe {
            let seen = (!sampler).then(|| {
                let gpu = (h.bitmap)(key.kind);
                if gpu == 0 {
                    0
                } else {
                    gpu.wrapping_add((key.base as u32 / 8).into())
                }
            });
            table.init(seen);
            let dummy = feo_m5_pool_dummy(key);
            let limit = if sampler {
                u64::MAX
            } else {
                (h.limit)(key.base, n)
            };
            let mut counts = Counts::default();
            let (mut dead, mut trans) = (Ids::default(), Ids::default());
            feo_ids_begin(h.marks);
            feo_ids_begin(h.marks.add(1));
            let mut retired = false;
            if sampler {
                let rid = feo_m5_pool_sampler(0, dummy);
                table.entry(0).write(rid);
                counts.real += i32::from(rid != dummy);
            }
            for i in i32::from(sampler)..n {
                let id = key.base + i;
                let item = self.entry(id, limit, &mut counts);
                if item.dead {
                    feo_ids_add(h.marks, &mut dead, id)
                }
                if item.transient == 1 {
                    feo_ids_add(h.marks.add(1), &mut trans, id)
                }
                retired |= item.transient != 0;
                let rid = if item.rid != 0 { item.rid } else { dummy };
                table.write(i as usize, rid, item.lead);
                counts.real += i32::from(rid != dummy);
            }
            table.entry(n as usize).write(dummy);
            let p = h.snapshots.add(k);
            free((*p).dead.v.cast());
            free((*p).trans.v.cast());
            feo_m5_pool_publish(k as i32, allocation, n, i32::from(table.buffer));
            // C has transferred the +1 buffer into the strong field. Keep it
            // untouched when replacing the rest of this slot's metadata.
            (*p).reg = r.reg;
            (*p).serial = r.serial;
            (*p).frame = h.frame();
            (*p).sub = if trans.n != 0 { r.sub } else { 0 };
            (*p).trans_gen = if retired { *h.trans_gen } else { 0 };
            (*p).sync = r.sub;
            (*p).key = key;
            (*p).left = counts.left;
            (*p).required = counts.required;
            (*p).dead = dead;
            (*p).trans = trans;
            (*p).over = i32::from(sampler || *h.over != 0);
            (*p).handed = 1;
            let ms = feo_m5_pool_report(key, n, counts.real, counts.gone, counts.left, start);
            if !sampler {
                (*h.stats).elapsed += ms
            }
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m5_pool_gpu(registry: &Registry, key: Key) -> i32 {
    unsafe {
        Walk {
            host: &feo_m5_pool_host,
            registry,
            key,
        }
        .gpu()
    }
}
impl Walk<'_> {
    // On a full build every slot gets the same upload size threshold. A
    // patch uses the remaining frame budget after each changed registration.
    unsafe fn entry(&self, id: i32, limit: u64, counts: &mut Counts) -> Entry {
        let mut item = Entry {
            lead: u32::MAX,
            ..Default::default()
        };
        let key = self.key;
        let h = self.host;
        if id < 0 {
            return item;
        }
        if key.sampler != 0 {
            if id > 0 && id < self.registry.registered {
                item.rid = unsafe { feo_m5_pool_sampler(id, 0) }
            }
            return item;
        }
        let Some(raw) = self.registry.lookup(id) else {
            return item;
        };
        unsafe {
            let r = &*raw;
            let t = &r.texture;
            let buffer = t.desc.target == TARGET_BUFFER;
            if r.ok == 0 || key.kind == BUFFER && !buffer {
                return item;
            }
            if r.gone != 0 {
                counts.gone += 1;
                return item;
            }
            if r.view.is_null() && (h.live)(t) == 0 {
                counts.gone += 1;
                item.dead = true;
                return item;
            }
            let old = i32::from(r.tt1) - 1;
            if old >= 0 && old != key.kind && !h.can_fit(id, old, key.kind) {
                (h.type_note)(id, old, key.kind);
                return item;
            }
            if r.view.is_null() {
                let sparse = !t.pool.is_null() && (h.sparse)(t.pool) != 0;
                let compressible = t.desc.flags & 8 != 0;
                let compressed = matches!(t.desc.format,0x41..=0x50|0x79..=0x94);
                let want_overlap = r.retired != 0 && !buffer && !compressed && (h.storage)(t) == 0;
                let need_shared = !buffer || compressible || r.evicted != 0;
                let (mut serial, mut shared, mut overlap) = (0, 0, 0);
                (h.probe)(
                    t,
                    sparse.into(),
                    need_shared.into(),
                    want_overlap.into(),
                    &mut serial,
                    &mut shared,
                    &mut overlap,
                );
                let private = serial == 0 && shared == 0;
                if private && compressible && t.serial != 0 && (h.storage)(t) == 0 {
                    return item;
                }
                if private && want_overlap && overlap != 0 && feo_m5_pool_pair(t) == 0 {
                    return item;
                }
                let seen = h.seen(id, None);
                if r.evicted != 0
                    && !seen
                    && serial == 0
                    && ((r.retired != 0 && !buffer) || shared == 0)
                {
                    item.rid = if buffer {
                        (h.deferred)(r, key.kind, key.format, &mut item.lead)
                    } else if (h.storage)(t) != 0 {
                        h.stand(id, key.kind, raw)
                    } else {
                        0
                    };
                    return item;
                }
                if !buffer && shared == 0 {
                    let size = t.layout.size.max(1);
                    let mut requested = seen;
                    if size > limit && serial == 0 {
                        requested = seen || (h.eager)(r, key.kind) != 0;
                        if !requested || *h.requested >= REQUEST_BUDGET {
                            counts.left += 1;
                            counts.required += i32::from(requested);
                            item.rid = h.stand(id, key.kind, raw);
                            return item;
                        }
                    }
                    *h.spent = (*h.spent).wrapping_add(size);
                    if requested {
                        *h.requested = (*h.requested).wrapping_add(size)
                    }
                }
            }
            let mut view = ptr::null_mut();
            let mut kind = 0;
            let mut rid = feo_m5_pool_texture(id, &mut view, &mut kind, 0);
            if view.is_null() {
                let t = &(*raw).texture;
                if kind != u8::MAX
                    && !t.pool.is_null()
                    && (h.sparse)(t.pool) != 0
                    && (h.unmapped)(t.memory as u64) != 0
                {
                    item.rid = (h.deferred)(raw, key.kind, key.format, &mut item.lead)
                }
                return item;
            }
            let kind = i32::from(kind);
            let mut check = view;
            if kind == BUFFER && key.kind == BUFFER {
                check = feo_m5_pool_buffer(id, view, key.format, &mut rid, &mut item.lead);
                if check.is_null() {
                    return item;
                }
            }
            let rect = key.kind == 2 && (*raw).target() == 7 && h.seen(id, None);
            if rect {
                feo_m5_pool_checked(id, ptr::null_mut(), 1)
            }
            if kind != key.kind {
                rid = if h.can_fit(id, kind, key.kind) {
                    feo_m5_pool_fit(id, view, key.kind)
                } else {
                    0
                };
                if rid == 0 {
                    (h.type_note)(id, kind, key.kind);
                    return item;
                }
                let slot = match key.kind {
                    2 => 0,
                    3 => 1,
                    5 => 2,
                    _ => 3,
                };
                if !(*raw).alternate[slot].is_null() {
                    check = (*raw).alternate[slot]
                }
            }
            if *h.res_check != 0 {
                feo_m5_pool_checked(id, check, 0)
            }
            (h.sampled)(id);
            if (*raw).retired != 0 && !(*raw).view.is_null() {
                item.transient = if (*raw).transient_sub == self.registry.sub {
                    1
                } else {
                    2
                };
            }
            item.rid = rid;
        }
        item
    }
}

impl Host {
    // A scan may discover many IDs belonging to one table. Its first write
    // forks only if a previous encoder has actually consumed this buffer.
    unsafe fn set(
        &self,
        k: usize,
        mut table: Table,
        at: usize,
        rid: u64,
        lead: u32,
        forked: &mut u32,
    ) {
        unsafe {
            if table.same(at, rid, lead) {
                return;
            }
            let p = self.snapshots.add(k);
            if *forked & (1 << k) == 0 && (*p).handed != 0 {
                let copy = feo_m5_pool_allocate(k as i32, 0);
                if copy.object.is_null() {
                    return;
                }
                table.data = copy.data;
                feo_m5_pool_publish(k as i32, copy, -1, 0);
                (*p).handed = 0;
                *forked |= 1 << k;
            }
            table.write(at, rid, lead);
            (self.log)(k as i32, at as u32, rid, lead);
        }
    }
    unsafe fn scan(&self, id: i32, r: *mut Registration, sub: u64, forked: &mut u32, stand: bool) {
        unsafe {
            let mut view = ptr::null_mut();
            let mut kind = 0;
            let resource = if stand {
                kind = (*r).stand_tt1.wrapping_sub(1);
                (*r).stand_rid
            } else {
                let tr = feo_m5_pool_texture(id, &mut view, &mut kind, 1);
                if view.is_null() || tr == 0 {
                    return;
                }
                tr
            };
            let kind = i32::from(kind);
            let temporary = (*r).retired != 0 && (*r).transient_sub == sub;
            let retired = (*r).retired != 0 && !(*r).view.is_null();
            for k in 0..SLOTS {
                let q = self.snapshots.add(k);
                let key = (*q).key;
                let at = id.wrapping_sub(key.base);
                if (*q).buffer.is_null() || key.sampler != 0 || at < 0 {
                    continue;
                }
                if stand && (key.kind != kind || key.buffer()) {
                    continue;
                }
                let table = Table::open(&*q);
                let at = at as usize;
                if at >= table.n {
                    continue;
                }
                if stand {
                    if *table.entry(at) == *table.entry(table.n) {
                        self.set(k, table, at, resource, u32::MAX, forked)
                    }
                    continue;
                }
                let mut rid = resource;
                if kind != key.kind {
                    if key.buffer() || !self.seen(id, Some(key.kind)) {
                        continue;
                    }
                    rid = if self.can_fit(id, kind, key.kind) {
                        feo_m5_pool_fit(id, view, key.kind)
                    } else {
                        0
                    };
                    if rid == 0 {
                        (self.type_note)(id, kind, key.kind);
                        continue;
                    }
                }
                let mut lead = u32::MAX;
                if key.buffer()
                    && feo_m5_pool_buffer(id, view, key.format, &mut rid, &mut lead).is_null()
                {
                    continue;
                }
                self.set(k, table, at, rid, lead, forked);
                (self.sampled)(id);
                if temporary {
                    feo_ids_push(&raw mut (*q).trans, id);
                    if (*q).sub == 0 {
                        (*q).sub = sub
                    }
                }
                if retired && (*q).trans_gen == 0 {
                    (*q).trans_gen = *self.trans_gen
                }
            }
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m5_pool_resolve(
    id: i32,
    r: *mut Registration,
    sub: u64,
    forked: &mut u32,
) {
    unsafe { feo_m5_pool_host.scan(id, r, sub, forked, false) }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m5_pool_inspect(r: &Registry) {
    unsafe {
        let h = &feo_m5_pool_host;
        for k in 0..SLOTS {
            let q = &*h.snapshots.add(k);
            if q.buffer.is_null()
                || q.key.sampler != 0
                || q.sync != r.sub
                || q.reg != r.reg
                || q.serial != r.serial
                || (q.sub != 0 && q.sub != r.sub)
                || (q.trans_gen != 0 && q.trans_gen != r.trans_gen)
            {
                continue;
            }
            let table = Table::open(q);
            let dummy = *table.entry(table.n);
            for i in 0..table.n {
                let rid = *table.entry(i);
                if rid == 0 || rid == dummy {
                    continue;
                }
                let id = q.key.base + i as i32;
                let view = r.lookup(id).map_or(ptr::null_mut(), |v| (*v).matching(rid));
                feo_m5_pool_missing(k as i32, id, rid, view);
            }
        }
    }
}

const STAND_FRAME: u32 = 512;
#[repr(C)]
struct Stands {
    bits: [u32; WORDS],
    pending: u32,
    generated: u32,
    frame: u64,
}
impl Stands {
    fn update(&mut self, now: u64) {
        if self.frame != now {
            self.frame = now;
            self.generated = 0
        }
    }
    fn queue(&mut self, id: usize) {
        let mask = 1 << (id & 31);
        if let Some(w) = self.bits.get_mut(id / 32)
            && *w & mask == 0
        {
            *w |= mask;
            self.pending += 1;
        }
    }
}
impl Host {
    unsafe fn stand(&self, id: i32, kind: i32, reg: *const Registration) -> u64 {
        unsafe {
            if (*reg).stand.is_null()
                && (*reg).stand_no == 0
                && *self.over != 0
                && (self.stand_on)() != 0
            {
                let queue = &mut *self.stands;
                queue.update(self.frame());
                if queue.generated < STAND_FRAME {
                    queue.generated += (self.make)(id) as u32
                } else {
                    queue.queue(id as usize)
                }
            }
            if !(*reg).stand.is_null() && i32::from((*reg).stand_tt1) - 1 == kind {
                (*reg).stand_rid
            } else {
                0
            }
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m5_stand_scan(regs: *mut Registration, n: i32, forked: &mut u32) {
    unsafe {
        let h = &feo_m5_pool_host;
        let queue = &mut *h.stands;
        queue.update(h.frame());
        let end = (n as usize / 32 + 1).min(WORDS);
        for index in 0..end {
            if queue.pending == 0 || queue.generated >= STAND_FRAME {
                break;
            }
            let word = &mut queue.bits[index];
            while *word != 0 && queue.generated < STAND_FRAME {
                let id = index * 32 + word.trailing_zeros() as usize;
                *word &= *word - 1;
                queue.pending -= 1;
                if id >= n as usize {
                    continue;
                }
                let raw = regs.add(id);
                let r = &*raw;
                if r.ok == 0
                    || r.gone != 0
                    || !r.view.is_null()
                    || !r.stand.is_null()
                    || r.stand_no != 0
                {
                    continue;
                }
                let t = &r.texture;
                if (h.live)(t) == 0
                    || t.desc.flags & 8 != 0
                        && t.serial != 0
                        && (h.made)(t) == 0
                        && (h.storage)(t) == 0
                    || (h.made)(t) != 0
                    || (h.make)(id as i32) == 0
                {
                    continue;
                }
                queue.generated += 1;
                h.scan(id as i32, raw, 0, forked, true);
            }
        }
    }
}

// Spare slots each own a +1 buffer. The renderer clears them through ARC
// during teardown. Taking a slot moves that retain to the caller without
// messaging every candidate during the search.
const SPARES: usize = 96;
const LOGS: usize = 40;
const DEFAULT_CAP: u64 = 16 << 20;
#[repr(C)]
#[derive(Default)]
struct Spare {
    object: Obj,
    fence: u64,
    build: u64,
    position: u64,
    slot: i32,
    len: usize,
}
#[repr(C)]
struct Log {
    indices: *mut u32,
    values: *mut u64,
    leads: *mut u32,
    n: u64,
    build: u64,
    cap: u32,
}
#[repr(C)]
struct SparePool {
    buffers: *mut Spare,
    count: *mut i32,
    bytes: *mut u64,
    logs: *const Log,
    cap: *const usize,
    fail: *mut i32,
    done: *const AtomicU64,
    fence: *const AtomicU64,
    made: *mut u64,
    reused: *mut u64,
    replayed: *mut u64,
    entries: *mut u64,
    copied: *mut u64,
    ticks: *mut u64,
    snaps: *const Snapshot,
    stats: *const Stats,
    images: unsafe extern "C-unwind" fn() -> usize,
    length: unsafe extern "C-unwind" fn(Obj) -> usize,
}
const _: () =
    assert!(size_of::<Spare>() == 48 && size_of::<Log>() == 48 && size_of::<SparePool>() == 144);
unsafe extern "C" {
    fn feo_pool_take(logs: *const Log, buffers: *const Spare, n: i32, done: u64, len: usize)
    -> i32;
    fn feo_pool_evict(logs: *const Log, buffers: *const Spare, n: i32, done: u64) -> i32;
    fn feo_pool_patch(
        log: *const Log,
        slot: i32,
        buffers: *const Spare,
        n: i32,
        done: u64,
        len: usize,
        reason: *mut i32,
    ) -> i32;
    fn feo_plog_replay(
        log: *const Log,
        position: u64,
        has_lead: i32,
        src: *const u8,
        dst: *mut u8,
    ) -> u64;
}
unsafe extern "C-unwind" {
    static feo_m5_spares: SparePool;
    fn feo_query_new(length: usize, data: *mut *mut u32) -> Obj;
    fn feo_query_release(buffer: Obj);
    fn feo_m5_image_sink(kind: i32, format: i32, atom: i32) -> u64;
    fn feo_m5_image_seen() -> u64;
}
impl SparePool {
    unsafe fn used(&self) -> u64 {
        let mut sum = 0;
        for i in 0..SLOTS {
            unsafe {
                let b = (*self.snaps.add(i)).buffer;
                if !b.is_null() {
                    sum += (self.length)(b) as u64
                }
            }
        }
        sum
    }
    unsafe fn remove(&self, index: i32) -> Obj {
        unsafe {
            if index < 0 || index >= *self.count || *self.count > SPARES as i32 {
                return ptr::null_mut();
            }
            *self.count -= 1;
            let slot = self.buffers.add(index as usize);
            let old = slot.read();
            let last = self.buffers.add(*self.count as usize);
            if last != slot {
                slot.write(last.read())
            }
            last.write(Spare::default());
            *self.bytes -= old.len as u64;
            old.object
        }
    }
    unsafe fn take(&self, bytes: usize) -> Obj {
        let len = bytes.next_multiple_of(65536);
        unsafe {
            let index = feo_pool_take(
                self.logs,
                self.buffers,
                *self.count,
                (*self.done).load(Ordering::SeqCst),
                len,
            );
            if index >= 0 {
                *self.reused += 1;
                return self.remove(index);
            }
            if *self.fail != 0 {
                if *self.fail > 0 {
                    *self.fail -= 1
                }
                return ptr::null_mut();
            }
            let mut contents = ptr::null_mut();
            let object = feo_query_new(len, &mut contents);
            if !object.is_null() {
                *self.made += 1
            }
            object
        }
    }
    unsafe fn give(&self, object: Obj, len: usize, slot: i32, position: u64) {
        unsafe {
            let mut cap = *self.cap as u64;
            if cap == DEFAULT_CAP {
                let used = (self.images)() as u64 + self.used();
                cap = used.saturating_mul(3).clamp(DEFAULT_CAP, 256 << 20);
            }
            let done = (*self.done).load(Ordering::SeqCst);
            loop {
                if *self.count == 0
                    || (*self.count < SPARES as i32 && *self.bytes + len as u64 <= cap)
                {
                    break;
                }
                let oldest = feo_pool_evict(self.logs, self.buffers, *self.count, done);
                feo_query_release(self.remove(oldest))
            }
            if len as u64 > cap {
                feo_query_release(object);
                return;
            }
            let build = if (slot as usize) < LOGS {
                (*self.logs.add(slot as usize)).build
            } else {
                0
            };
            self.buffers.add(*self.count as usize).write(Spare {
                object,
                fence: (*self.fence).load(Ordering::SeqCst).wrapping_add(1),
                build,
                position,
                slot,
                len,
            });
            *self.bytes += len as u64;
            *self.count += 1;
        }
    }
    unsafe fn patch(&self, k: i32, original: Obj, len: usize, lead: i32) -> Obj {
        unsafe {
            let start = mach_absolute_time();
            let mut reason = 0;
            let log = self.logs.add(k as usize);
            let index = feo_pool_patch(
                log,
                k,
                self.buffers,
                *self.count,
                (*self.done).load(Ordering::SeqCst),
                len,
                &mut reason,
            );
            let object = if index < 0 {
                let copy = self.take(len);
                if !copy.is_null() {
                    *self.copied.add(reason as usize) += 1;
                    ptr::copy_nonoverlapping(
                        feo_m5_pool_contents(original),
                        feo_m5_pool_contents(copy),
                        len,
                    );
                }
                copy
            } else {
                let from = (*self.buffers.add(index as usize)).position;
                let copy = self.remove(index);
                *self.reused += 1;
                *self.entries += feo_plog_replay(
                    log,
                    from,
                    lead,
                    feo_m5_pool_contents(original),
                    feo_m5_pool_contents(copy),
                );
                *self.replayed += 1;
                copy
            };
            *self.ticks = (*self.ticks).wrapping_add(mach_absolute_time().wrapping_sub(start));
            object
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m5_spare_take(bytes: usize) -> Obj {
    unsafe { feo_m5_spares.take(bytes) }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m5_spare_give(object: Obj, len: usize, k: i32, position: u64) {
    unsafe { feo_m5_spares.give(object, len, k, position) }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m5_spare_patch(k: i32, object: Obj, len: usize, lead: i32) -> Obj {
    unsafe { feo_m5_spares.patch(k, object, len, lead) }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m5_spare_stats(values: *mut [u64; 14], numer: u32, denom: u32) {
    unsafe {
        let p = &feo_m5_spares;
        let s = &*p.stats;
        values.write([
            s.builds,
            (s.ms * 1000.0) as u64,
            s.patched,
            s.kept,
            s.pools,
            s.submissions,
            *p.replayed,
            *p.entries,
            *p.copied,
            *p.copied.add(1),
            *p.copied.add(2),
            (*p.ticks).wrapping_mul(numer.into()) / u64::from(denom) / 1000,
            p.used(),
            *p.bytes,
        ])
    }
}

fn fallback_index(key: Key, image: bool, atom: i32) -> usize {
    let element = (key.kind as u32 % 10 * 4 + (key.format as u32 & 3)) as usize;
    if key.sampler != 0 {
        0
    } else if !image {
        1 + element
    } else {
        41 + element * 3
            + if (0..3).contains(&atom) {
                atom as usize
            } else {
                0
            }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m5_pool_fallback(
    key: Key,
    image: i32,
    atom: i32,
    ready: *mut u8,
    data: *mut u8,
) -> i32 {
    let image = image != 0;
    let slot = fallback_index(key, image, atom);
    let offset = slot * 32;
    unsafe {
        if *ready.add(slot) == 0 {
            let sampled = key.sampler == 0 && !image;
            let dummy = if image && key.sampler == 0 {
                feo_m5_image_sink(key.kind, key.format, atom)
            } else {
                feo_m5_pool_dummy(key)
            };
            let seen = if sampled {
                (feo_m5_pool_host.bitmap)(key.kind)
            } else if key.sampler == 0 && !key.buffer() {
                feo_m5_image_seen()
            } else {
                0
            };
            if dummy == 0 || (sampled && seen == 0) {
                return -1;
            }
            let table = Table {
                data: data.add(offset),
                n: 0,
                buffer: key.buffer(),
            };
            table.data.write_bytes(0, 32);
            table.init(Some(seen));
            table.write(0, dummy, if image { 0 } else { u32::MAX });
            *ready.add(slot) = 1;
        }
    }
    offset as i32
}

// Cached selectors keep stand-in creation on the replay thread free of
// repeated Objective-C method lookup by name. The C owner releases heaps
// during teardown. Each registration likewise owns one +1 texture.
use std::{
    ffi::{CString, c_char},
    sync::OnceLock,
};
#[link(name = "objc")]
unsafe extern "C" {
    fn objc_getClass(name: *const c_char) -> Obj;
    fn sel_registerName(name: *const c_char) -> Obj;
    fn objc_msgSend();
    fn objc_release(object: Obj);
    fn dm_log(format: *const c_char, ...);
    fn clock_gettime_nsec_np(clock: u32) -> u64;
    fn nvn_sparse_mapped(pool: *const c_void, addr: u64, n: u64) -> i32;
    fn rb_packed_shift(f: i32) -> i32;
    fn rgb3_comp_bytes(f: i32) -> i32;
    fn nvn_fmt_to_mtl(f: i32, pf: *mut u32, swizzle: *mut u8) -> i32;
    fn tex_need_pfv(base: usize, view: usize) -> i32;
}
macro_rules! metal {
    ($receiver:expr, $name:literal $(,$ty:ty=>$value:expr)*; $out:ty) => {{
        static SELECTOR:OnceLock<usize>=OnceLock::new();
        let selector=*SELECTOR.get_or_init(||sel_registerName($name.as_ptr()) as usize) as Obj;
        let call:unsafe extern "C-unwind" fn(Obj,Obj $(,$ty)*)->$out=core::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        call($receiver,selector $(,$value)*)
    }}
}
struct Owned(Obj);
impl Owned {
    fn into_raw(self) -> Obj {
        let object = self.0;
        core::mem::forget(self);
        object
    }
}
impl Drop for Owned {
    fn drop(&mut self) {
        unsafe { objc_release(self.0) }
    }
}

#[repr(C)]
struct Shape {
    level: u32,
    count: u32,
    width: u32,
    height: u32,
    step: u32,
    nx: u32,
    ny: u32,
}
#[repr(C)]
struct StandStats {
    made: u64,
    picked: u64,
    full: u64,
    ns: u64,
    first_stand: u64,
    first_dummy: u64,
    big: u64,
    stale: u64,
    sparse: u64,
    unmapped: u64,
    frame: u64,
    last: u64,
    logged_frame: u64,
    logged: u32,
    gather: *mut u8,
}
type TextureType = unsafe extern "C-unwind" fn(i32, i32) -> usize;
#[repr(C)]
struct StandHost {
    stats: *mut StandStats,
    device: *const Obj,
    heaps: *mut Obj,
    count: *mut i32,
    current: *mut i32,
    live: *mut u64,
    done: *const u64,
    texture_type: TextureType,
    swizzle: unsafe extern "C-unwind" fn(*const Registration, usize, i32, *mut u8, *mut u32) -> i32,
    resident: unsafe extern "C-unwind" fn(Obj),
}
#[repr(C)]
struct Region {
    origin: [usize; 3],
    extent: [usize; 3],
}
#[repr(C)]
struct Channels([u8; 4]);
const _: () = assert!(
    size_of::<StandStats>() == 120 && size_of::<StandHost>() == 80 && size_of::<Shape>() == 28
);
unsafe extern "C-unwind" {
    static feo_m5_stand_host: StandHost;
    fn feo_stand_shape(t: *const Texture, out: *mut Shape) -> i32;
    fn feo_stand_layers(
        r: *const Registration,
        first: *mut u32,
        n: *mut u32,
        kind: *mut usize,
        texture_type: TextureType,
    ) -> i32;
    fn feo_stand_span(t: *const Texture, layer: u32, level: u32, lo: *mut u64, hi: *mut u64)
    -> i32;
    fn feo_stand_fill(
        t: *const Texture,
        shape: *const Shape,
        first: u32,
        n: u32,
        dst: Obj,
        sum: *mut u64,
        gather: *mut *mut u8,
        unmapped: *mut u64,
    ) -> i32;
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_stand_upload(
    dst: Obj,
    width: u32,
    height: u32,
    level: u32,
    layer: u32,
    bytes: *const u8,
    pitch: usize,
    len: usize,
) {
    let region = Region {
        origin: [0; 3],
        extent: [width as usize, height as usize, 1],
    };
    unsafe {
        metal!(dst,c"replaceRegion:mipmapLevel:slice:withBytes:bytesPerRow:bytesPerImage:",Region=>region,usize=>level as usize,usize=>layer as usize,*const u8=>bytes,usize=>pitch,usize=>len;())
    }
}
fn first_log() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DM_NVN_POOL_FIRST").is_some())
}
struct Layers {
    shape: Shape,
    first: u32,
    count: u32,
    kind: usize,
}
impl StandHost {
    unsafe fn layers(&self, r: &Registration) -> Option<Layers> {
        let mut shape = MaybeUninit::uninit();
        let (mut first, mut count, mut kind) = (0, 0, 0);
        unsafe {
            if feo_stand_layers(r, &mut first, &mut count, &mut kind, self.texture_type) == 0
                || feo_stand_shape(&r.texture, shape.as_mut_ptr()) == 0
            {
                return None;
            }
            Some(Layers {
                first,
                count,
                kind,
                shape: shape.assume_init(),
            })
        }
    }
    unsafe fn fill(&self, t: &Texture, layers: &Layers, texture: Obj, sum: *mut u64) -> bool {
        unsafe {
            feo_stand_fill(
                t,
                &layers.shape,
                layers.first,
                layers.count,
                texture,
                sum,
                &raw mut (*self.stats).gather,
                &raw mut (*self.stats).unmapped,
            ) != 0
        }
    }

    // Try the last successful heap first. A newly allocated heap must join
    // the residency set before a table points at one of its textures.
    unsafe fn allocate(&self, descriptor: Obj) -> Owned {
        unsafe {
            let count = *self.count as usize;
            for i in 0..count {
                let at = (*self.current as usize + i) % count;
                let t =
                    metal!(*self.heaps.add(at),c"newTextureWithDescriptor:",Obj=>descriptor;Obj);
                if !t.is_null() {
                    *self.current = at as i32;
                    return Owned(t);
                }
            }
            if count == 32 {
                (*self.stats).full += 1;
                return Owned(ptr::null_mut());
            }
            let hd = Owned(metal!(objc_getClass(c"MTLHeapDescriptor".as_ptr()),c"new";Obj));
            metal!(hd.0,c"setType:",usize=>0;());
            metal!(hd.0,c"setSize:",usize=>4<<20;());
            metal!(hd.0,c"setStorageMode:",usize=>0;());
            let heap = Owned(metal!(*self.device,c"newHeapWithDescriptor:",Obj=>hd.0;Obj));
            if heap.0.is_null() {
                (*self.stats).full += 1;
                return Owned(ptr::null_mut());
            }
            (self.resident)(heap.0);
            *self.current = count as i32;
            *self.count += 1;
            let heap = heap.into_raw();
            self.heaps.add(count).write(heap);
            Owned(metal!(heap,c"newTextureWithDescriptor:",Obj=>descriptor;Obj))
        }
    }
    unsafe fn descriptor(&self, r: &Registration, layers: &Layers) -> Option<Owned> {
        let (mut format, mut view) = (0, 0);
        let mut swizzle = [0u8; 4];
        unsafe {
            if nvn_fmt_to_mtl(r.texture.desc.format, &mut format, ptr::null_mut()) == 0
                || format == 0
            {
                return None;
            }
            let changed = (self.swizzle)(r, format as usize, 0, swizzle.as_mut_ptr(), &mut view);
            if view != 0 && view != format {
                if tex_need_pfv(format as usize, view as usize) != 0 {
                    return None;
                }
                format = view
            }
            let d = Owned(metal!(objc_getClass(c"MTLTextureDescriptor".as_ptr()),c"new";Obj));
            metal!(d.0,c"setTextureType:",usize=>layers.kind;());
            metal!(d.0,c"setPixelFormat:",usize=>format as usize;());
            metal!(d.0,c"setWidth:",usize=>layers.shape.width as usize;());
            metal!(d.0,c"setHeight:",usize=>layers.shape.height as usize;());
            metal!(d.0,c"setMipmapLevelCount:",usize=>layers.shape.count as usize;());
            if layers.kind == 3 {
                metal!(d.0,c"setArrayLength:",usize=>layers.count as usize;())
            }
            metal!(d.0,c"setStorageMode:",usize=>0;());
            metal!(d.0,c"setUsage:",usize=>1;());
            if changed != 0 {
                metal!(d.0,c"setSwizzle:",Channels=>Channels(swizzle);())
            }
            Some(d)
        }
    }
    unsafe fn make(&self, raw: *mut Registration) -> bool {
        unsafe {
            (*raw).stand_no = 1;
            let r = &*raw;
            let t = &r.texture;
            let d = &t.desc;
            if t.memory.is_null()
                || d.samples > 1
                || d.width > 16384
                || d.height > 16384
                || matches!(d.format, 0x31..=0x36)
                || rb_packed_shift(d.format) != 0
                || rgb3_comp_bytes(d.format) != 0
                || d.flags & 80 != 0
            {
                return false;
            }
            let sparse = !t.pool.is_null() && (feo_m5_pool_host.sparse)(t.pool) != 0;
            if d.flags & 32 != 0 && !sparse {
                return false;
            }
            let Some(layers) = self.layers(r) else {
                return false;
            };
            if d.flags & 32 != 0 {
                let (mut x, mut y, mut z) = (0, 0, 0);
                let tail = crate::layout::nvn_tex_sparse_tiles(d, &mut x, &mut y, &mut z);
                if tail < 0 || layers.shape.level < tail as u32 {
                    return false;
                }
            }
            if sparse {
                for layer in layers.first..layers.first + layers.count {
                    let (mut lo, mut hi) = (0, 0);
                    if feo_stand_span(t, layer, layers.shape.level, &mut lo, &mut hi) == 0 {
                        return false;
                    }
                    if nvn_sparse_mapped(t.pool, (t.memory as u64).wrapping_add(lo), hi - lo) == 0 {
                        (*self.stats).unmapped += 1;
                        (*raw).stand_no = 2;
                        return false;
                    }
                }
            }
            let Some(desc) = self.descriptor(r, &layers) else {
                return false;
            };
            let texture = self.allocate(desc.0);
            let before = (*self.stats).unmapped;
            let mut sum = 0;
            let log = first_log();
            if texture.0.is_null()
                || !self.fill(
                    t,
                    &layers,
                    texture.0,
                    if log { &mut sum } else { ptr::null_mut() },
                )
            {
                if (*self.stats).unmapped != before {
                    (*raw).stand_no = 2
                }
                return false;
            }
            if log {
                (*raw).stand_sum = sum
            }
            (*raw).stand = texture.into_raw();
            (*raw).stand_rid = metal!((*raw).stand,c"gpuResourceID";u64);
            (*raw).stand_tt1 = layers.kind as u8 + 1;
            (*self.stats).made += 1;
            *self.live += 1;
            (*self.stats).picked += u64::from(layers.shape.step != 0);
            (*self.stats).sparse += u64::from(sparse);
            true
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m5_stand_make(r: *mut Registration) -> i32 {
    unsafe {
        let before = clock_gettime_nsec_np(8);
        let h = &feo_m5_stand_host;
        let made = h.make(r);
        (*h.stats).ns += clock_gettime_nsec_np(8).wrapping_sub(before);
        made.into()
    }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m5_first_read(id: i32, frame: u64, r: &Registration) {
    let texture = &r.texture;
    let d = &texture.desc;
    unsafe {
        let ops = &feo_m5_pool_host;
        if r.ok == 0
            || r.gone != 0
            || !r.view.is_null()
            || (ops.live)(texture) == 0
            || d.flags & 8 != 0
                && texture.serial != 0
                && (ops.made)(texture) == 0
                && (ops.storage)(texture) == 0
            || (ops.made)(texture) != 0
        {
            return;
        }
        let h = &feo_m5_stand_host;
        let log = first_log();
        let mut sum = 0;
        let stale = !r.stand.is_null()
            && log
            && h.layers(r).is_none_or(|l| {
                !h.fill(texture, &l, ptr::null_mut(), &mut sum) || sum != r.stand_sum
            });
        let s = &mut *h.stats;
        if !r.stand.is_null() {
            s.first_stand += 1;
            s.stale += u64::from(stale)
        } else {
            s.first_dummy += 1;
            s.big += u64::from(texture.layout.size >= 256 << 10)
        }
        if frame != s.logged_frame {
            s.logged_frame = frame;
            s.logged = 0
        }
        if !log || s.logged >= 32 {
            return;
        }
        s.logged += 1;
        let found = if stale {
            c"its stand-in, written since"
        } else if !r.stand.is_null() {
            c"its stand-in"
        } else if r.stand_no == 2 {
            c"the dummy (its stand-in waits for a mapping)"
        } else if r.stand_no != 0 {
            c"the dummy (no stand-in for it)"
        } else {
            c"the dummy"
        };
        let bit = |i: u32| i32::from((r.view_flags >> i) & 1);
        dm_log(c"[dm] [nvn-mtl] [pool] frame %llu: texture ID %d read before its texture was made, found %s: ser=%llu %ux%u format %#x target %d levels %u flags %#x, %llu KB, registered %llu frames before; view %d (format %d:%#x levels %d:%u+%u layers %d:%u+%u target %d:%d swizzle %d)".as_ptr(),
            frame,id,found.as_ptr(),texture.serial,d.width,d.height,d.format,d.target,d.levels,d.flags,texture.layout.size>>10,
            frame.wrapping_sub(r.registered),r.has_view,bit(2),u32::from(r.view_format),bit(0),u32::from(r.base_level),u32::from(r.levels),
            bit(1),u32::from(r.min_layer),u32::from(r.layers),bit(3),i32::from(r.target),bit(4));
    }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m5_stand_report(frame: u64) {
    unsafe {
        let h = &feo_m5_stand_host;
        let s = &mut *h.stats;
        let now = s.made + s.first_stand + s.first_dummy;
        if frame < s.frame.wrapping_add(300) || now == s.last {
            return;
        }
        s.frame = frame;
        s.last = now;
        let note = if s.stale != 0 {
            CString::new(format!(
                " ({} written since the stand-in was made)",
                s.stale
            ))
            .unwrap()
        } else {
            CString::default()
        };
        dm_log(c"[dm] [nvn-mtl] pool stand-ins up to frame %llu: %llu made in %.1f ms (%llu of them a level cut down, %llu in a sparse pool; %llu of a sparse pool not made: a page unmapped), %llu gave way to their texture, %llu held now in %d heaps of %u MB (%llu not made: the heaps were full), %u waiting; first reads of a texture not made found a stand-in %llu times%s and the dummy %llu times (%llu of them textures of 256 KB or more)".as_ptr(),
            frame,s.made,s.ns as f64/1e6,s.picked,s.sparse,s.unmapped,*h.done,*h.live,*h.count,4u32,s.full,(*feo_m5_pool_host.stands).pending,
            s.first_stand,note.as_ptr(),s.first_dummy,s.big);
    }
}

// Render-target liveness. Keep registry and serial locks disjoint in the
// periodic pass. When both are needed (idle package reclamation), acquire
// the registry lock first. The usage map lock is always innermost.
use crate::metal_helpers::{Map, nvn_hm_clear, nvn_hm_del, nvn_hm_get, nvn_hm_put};
use core::sync::atomic::AtomicI32;
use std::collections::{HashMap, HashSet};
unsafe extern "C" {
    fn os_unfair_lock_lock(lock: *mut u32);
    fn os_unfair_lock_unlock(lock: *mut u32);
    fn objc_autoreleasePoolPush() -> Obj;
    fn objc_autoreleasePoolPop(token: Obj);
    fn objc_retain(object: Obj) -> Obj;
    fn own_alias_buf_any() -> i32;
    fn own_alias_trim_buf_locked(frames: u32, subs: u32, limit: u32) -> u32;
    fn own_alias_dead_locked(
        now: u32,
        idle: u32,
        alias_idle: u32,
        stamp: unsafe extern "C" fn(Obj, *mut Usage) -> i32,
        max: u32,
        serials: *mut *mut u64,
        count: *mut u32,
    ) -> Dead;
}
struct Pool(Obj);
impl Pool {
    fn new() -> Self {
        Self(unsafe { objc_autoreleasePoolPush() })
    }
}
impl Drop for Pool {
    fn drop(&mut self) {
        unsafe { objc_autoreleasePoolPop(self.0) }
    }
}
struct Lock(*mut u32);
impl Lock {
    unsafe fn acquire(lock: *mut u32) -> Self {
        unsafe { os_unfair_lock_lock(lock) }
        Self(lock)
    }
}
impl Drop for Lock {
    fn drop(&mut self) {
        unsafe { os_unfair_lock_unlock(self.0) }
    }
}
#[repr(C)]
#[derive(Default)]
struct Dead {
    n: u32,
    serials: u32,
    pinned: u32,
    bytes: u64,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct Usage {
    used: u32,
    write: u32,
    shared: Obj,
    unheld_only: u8,
}
#[repr(C)]
struct Record {
    stamp: Usage,
    pass: u32,
}
#[repr(C)]
struct Targets {
    registry: *mut u32,
    serial: *mut u32,
    lock: *mut u32,
    regs: *const *mut Registration,
    count: *const i32,
    now: *const u32,
    last: *mut u32,
    pass: *mut u32,
    uses: *mut Map,
    gone: *mut Map,
    remade: *const u64,
    images: *const u64,
    released: *mut u64,
    bytes: *mut u64,
    serials: *mut u64,
    pinned: *mut u64,
    ns: *mut u64,
    passes: *mut u64,
    report_frame: *mut u64,
    report_count: *mut u64,
    stamp: unsafe extern "C-unwind" fn(u32, i32),
    find: unsafe extern "C-unwind" fn(Obj) -> *mut Record,
    release: unsafe extern "C-unwind" fn(*mut Registration),
    clear: unsafe extern "C-unwind" fn(i32),
}
const _: () =
    assert!(size_of::<Record>() == 32 && size_of::<Dead>() == 24 && size_of::<Targets>() == 192);
unsafe extern "C-unwind" {
    static feo_m5_targets: Targets;
}
unsafe extern "C" fn mark_use(object: Obj, out: *mut Usage) -> i32 {
    unsafe {
        let h = &feo_m5_targets;
        {
            let _guard = Lock::acquire(h.lock);
            let rec = nvn_hm_get(h.uses, (&raw const object).cast()).cast::<Record>();
            if rec.is_null() {
                return 0;
            }
            (*rec).pass = *h.pass;
            out.write((*rec).stamp);
        }
        // Writable images with live serials are immediately materialized by
        // image pools. Keep them until unheld to avoid repeated eviction.
        if (*out).unheld_only == 0
            && *h.images != 0
            && metal!(object,c"respondsToSelector:",Obj=>sel_registerName(c"usage".as_ptr());bool)
            && metal!(object,c"usage";usize) & 2 != 0
        {
            (*out).unheld_only = 1
        }
        1
    }
}
impl Targets {
    unsafe fn stamp_recent(&self, now: u32, since: u32) {
        unsafe {
            let _registry = Lock::acquire(self.registry);
            (self.stamp)(now, 1);
            let _usage = Lock::acquire(self.lock);
            if (*self.uses).n == 0 {
                return;
            }
            for i in 0..*self.count {
                let r = &*(*self.regs).add(i as usize);
                if r.ok == 0 || r.view.is_null() || r.used < since {
                    continue;
                }
                let record = (self.find)(r.view);
                if !record.is_null() {
                    (*record).stamp.used = (*record).stamp.used.max(r.used)
                }
            }
        }
    }
    unsafe fn discard(&self, r: *mut Registration, i: i32) {
        unsafe {
            (self.release)(r);
            (*r).evicted = 1;
            (self.clear)(i)
        }
    }
    unsafe fn drop_serials(&self, serials: &[u64]) {
        if serials.is_empty() {
            return;
        }
        unsafe {
            let _registry = Lock::acquire(self.registry);
            for &serial in serials {
                let mut head = (feo_m5_pool_host.head)(serial);
                while head != 0 {
                    let r = (*self.regs).add((head - 1) as usize);
                    self.discard(r, head - 1);
                    head = (*r).next
                }
            }
        }
    }
    unsafe fn prune(&self, serials: &[u64]) -> (u32, u64) {
        unsafe {
            let _guard = Lock::acquire(self.lock);
            if (*self.gone).n > 65536 {
                nvn_hm_clear(self.gone, None)
            }
            for serial in serials {
                nvn_hm_put(
                    self.gone,
                    ptr::from_ref(serial).cast(),
                    ptr::without_provenance_mut(1),
                );
            }
            let table = self.uses;
            let mut remove = Vec::new();
            // nvn_hm_del shifts the rest of a probe run. Collect all keys
            // before deleting any records, even across a wrapped run.
            for i in 0..(*table).cap as usize {
                let rec = (*(*table).vals.add(i)).cast::<Record>();
                if rec.is_null() || (*rec).pass == *self.pass {
                    continue;
                }
                if remove.try_reserve(1).is_err() {
                    break;
                }
                remove.push((*table).keys.cast::<usize>().add(i).read_unaligned());
            }
            for key in remove {
                free(nvn_hm_del(table, (&raw const key).cast()))
            }
            ((*table).n, *self.remade)
        }
    }
    unsafe fn active(&self) -> bool {
        unsafe {
            let _guard = Lock::acquire(self.lock);
            (*self.uses).n != 0
        }
    }
    unsafe fn report(&self, start: u64, dead: &Dead, live: u32, remade: u64) {
        unsafe {
            *self.released += u64::from(dead.n);
            *self.bytes += dead.bytes;
            *self.serials += u64::from(dead.serials);
            *self.pinned += u64::from(dead.pinned);
            *self.ns += clock_gettime_nsec_np(8).wrapping_sub(start);
            *self.passes += 1;
            let frame = feo_m5_pool_host.frame();
            if frame >= (*self.report_frame).wrapping_add(300)
                && *self.report_count != *self.released
            {
                *self.report_frame = frame;
                *self.report_count = *self.released;
                dm_log(c"[dm] [nvn-mtl] render targets drawn over and unused for %u s, released up to frame %llu: %llu textures, %llu MB (%llu serial entries with them; %llu kept by a pin), %llu made again; %u covered now; %llu passes, %.2f ms in all".as_ptr(),3u32,frame,*self.released,*self.bytes>>20,*self.serials,*self.pinned,remade,live,*self.passes,*self.ns as f64/1e6);
            }
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m5_targets_pass(idle: u32, max: u32, alias_idle: u32) -> Dead {
    let _pool = Pool::new();
    unsafe {
        let h = &feo_m5_targets;
        let start = clock_gettime_nsec_np(8);
        let now = *h.now;
        let since = if *h.last <= now { *h.last } else { 0 };
        *h.last = now;
        {
            let _guard = Lock::acquire(h.lock);
            *h.pass = (*h.pass).wrapping_add(1)
        }
        h.stamp_recent(now, since);
        let mut dead = Dead::default();
        if !h.active() && own_alias_buf_any() == 0 {
            return dead;
        }
        let mut data = ptr::null_mut();
        let mut n = 0;
        {
            let _serial = Lock::acquire(h.serial);
            let (frames, subs, limit) = if max == u32::MAX {
                (alias_idle, 512, u32::MAX)
            } else {
                (180, 4096, 4096)
            };
            own_alias_trim_buf_locked(frames, subs, limit);
            if h.active() {
                dead =
                    own_alias_dead_locked(now, idle, alias_idle, mark_use, max, &mut data, &mut n)
            }
        }
        if !h.active() {
            free(data.cast());
            return dead;
        }
        let serials = if n == 0 {
            &[]
        } else {
            core::slice::from_raw_parts(data, n as usize)
        };
        h.drop_serials(serials);
        let (live, remade) = h.prune(serials);
        free(data.cast());
        h.report(start, &dead, live, remade);
        dead
    }
}

// Package idle reclamation takes a stable +1 snapshot before dropping the
// registry and serial locks. The second locked phase checks current pins
// and sharing again before detaching anything from the owner tables.
#[repr(C)]
struct Eviction {
    shared: *mut Map,
    views: *mut Map,
    reasons: *mut [u32; 5],
    count: *const AtomicU64,
    bytes: *const AtomicU64,
    sweep_last: *mut u32,
    sweeps: *const AtomicU64,
    swept: *const AtomicU64,
    trims: *const AtomicU64,
    freed: *const AtomicU64,
    pressure: *const AtomicI32,
    enabled: *mut i32,
    messages: *mut [u32; 2],
    bump: unsafe extern "C" fn(i32, i32),
    level: unsafe extern "C" fn() -> i32,
    allocated: unsafe extern "C" fn() -> u64,
}
const _: () = assert!(size_of::<Eviction>() == 128);
unsafe extern "C-unwind" {
    static feo_m5_eviction: Eviction;
    fn feo_m5_package_list(state: Obj);
    fn feo_m5_package_drop(state: Obj);
    fn feo_m5_package_category(object: Obj) -> i32;
    fn feo_m5_package_held(object: Obj) -> i32;
    fn feo_m5_package_size(object: Obj) -> u64;
    fn feo_m5_package_ref(object: Obj) -> Obj;
    fn feo_m5_view_free(set: Obj);
}
unsafe extern "C" {
    fn res_budget_pressure(bytes: u64, budget: u64) -> i32;
    fn getenv(key: *const c_char) -> *mut c_char;
    fn atoi(value: *const c_char) -> i32;
}
struct Package {
    _owned: Owned,
    last: u32,
}
#[derive(Default)]
struct Candidates {
    serials: HashMap<u64, Obj>,
    packages: HashMap<Obj, Package>,
}
impl Candidates {
    fn note(
        &mut self,
        serial: u64,
        object: Obj,
        ghost: bool,
        used: u32,
        retain: impl FnOnce() -> Owned,
    ) {
        if ghost {
            self.serials.entry(serial).or_insert(object);
        } else {
            self.serials.insert(serial, object);
        }
        self.packages.entry(object).or_insert_with(|| Package {
            _owned: retain(),
            last: used,
        });
    }
    fn stamp(&mut self, serial: u64, used: u32) {
        if let Some(object) = self.serials.get(&serial)
            && let Some(p) = self.packages.get_mut(object)
        {
            p.last = p.last.max(used)
        }
    }
    fn select(
        &self,
        now: u32,
        idle: u32,
        reasons: &mut [u32; 5],
        category: impl Fn(Obj) -> i32,
    ) -> HashSet<Obj> {
        *reasons = [self.packages.len() as u32, 0, 0, 0, 0];
        self.packages
            .iter()
            .filter_map(|(&object, p)| {
                let why = if now < p.last || now - p.last < idle {
                    1
                } else {
                    category(object)
                };
                if why == 0 {
                    Some(object)
                } else {
                    reasons[why as usize] += 1;
                    None
                }
            })
            .collect()
    }
}
struct Victims {
    members: HashSet<Obj>,
    gone: Map,
}
impl Victims {
    fn new(members: HashSet<Obj>) -> Self {
        Self {
            members,
            gone: Map {
                keys: ptr::null_mut(),
                vals: ptr::null_mut(),
                klen: 8,
                cap: 0,
                n: 0,
            },
        }
    }
    unsafe fn drop_views(&self, h: &Targets, e: &Eviction) {
        unsafe {
            for i in 0..*h.count {
                let r = (*h.regs).add(i as usize);
                if (*r).ok == 0
                    || (*r).texture.serial == 0
                    || nvn_hm_get(&self.gone, (&raw const (*r).texture.serial).cast()).is_null()
                {
                    continue;
                }
                (h.release)(r);
                (*r).evicted = 1;
                (e.bump)(i, 0);
                (h.clear)(i);
            }
            for i in 0..self.gone.cap as usize {
                if (*self.gone.vals.add(i)).is_null() {
                    continue;
                }
                let set = nvn_hm_del(e.views, self.gone.keys.add(i * 8));
                if !set.is_null() {
                    feo_m5_view_free(set)
                }
            }
        }
    }
    unsafe fn unlink_packages(&self, shared: *mut Map) {
        let mut keys = Vec::<[u8; 56]>::new();
        unsafe {
            for i in 0..(*shared).cap as usize {
                let pm = (*(*shared).vals.add(i)).cast::<Map>();
                if pm.is_null() {
                    continue;
                }
                for j in 0..(*pm).cap as usize {
                    let reference = *(*pm).vals.add(j);
                    if reference.is_null() || !self.members.contains(&feo_m5_package_ref(reference))
                    {
                        continue;
                    }
                    if keys.try_reserve(1).is_err() {
                        break;
                    }
                    keys.push((*pm).keys.add(j * 56).cast::<[u8; 56]>().read_unaligned());
                }
                for key in keys.drain(..) {
                    let old = nvn_hm_del(pm, key.as_ptr());
                    if !old.is_null() {
                        objc_release(old)
                    }
                }
            }
        }
    }
}
impl Drop for Victims {
    fn drop(&mut self) {
        unsafe {
            free(self.gone.keys.cast());
            free(self.gone.vals.cast());
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m5_package_note(
    state: Obj,
    serial: u64,
    object: Obj,
    ghost: i32,
    used: u32,
) {
    unsafe {
        (*state.cast::<Candidates>()).note(serial, object, ghost != 0, used, || {
            Owned(objc_retain(object))
        })
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m5_package_victim(state: Obj, object: Obj) -> i32 {
    unsafe { (*state.cast::<Victims>()).members.contains(&object).into() }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m5_package_gone(state: Obj, serial: u64) {
    unsafe {
        nvn_hm_put(
            &raw mut (*state.cast::<Victims>()).gone,
            (&raw const serial).cast(),
            ptr::without_provenance_mut(1),
        );
    }
}
impl Eviction {
    unsafe fn evict(&self, idle: u32, out: *mut u32) -> u64 {
        let _pool = Pool::new();
        let mut found = Candidates::default();
        unsafe {
            let h = &feo_m5_targets;
            let now = *h.now;
            if !out.is_null() {
                out.write(0)
            }
            {
                let _registry = Lock::acquire(h.registry);
                let _serial = Lock::acquire(h.serial);
                (h.stamp)(now, 0);
                feo_m5_package_list((&raw mut found).cast());
                for i in 0..*h.count {
                    let r = &*(*h.regs).add(i as usize);
                    if r.ok != 0 && r.texture.serial != 0 {
                        found.stamp(r.texture.serial, r.used)
                    }
                }
            }
            let members = found.select(now, idle, &mut *self.reasons, |object| {
                feo_m5_package_category(object)
            });
            if members.is_empty() {
                return 0;
            }
            let mut victims = Victims::new(members);
            let mut bytes = 0;
            {
                let _registry = Lock::acquire(h.registry);
                {
                    let _serial = Lock::acquire(h.serial);
                    let before = victims.members.len();
                    victims
                        .members
                        .retain(|&object| feo_m5_package_held(object) == 0);
                    (*self.reasons)[4] = (before - victims.members.len()) as u32;
                    if victims.members.is_empty() {
                        return 0;
                    }
                    feo_m5_package_drop((&raw mut victims).cast());
                    victims.unlink_packages(self.shared);
                    for &object in &victims.members {
                        bytes += feo_m5_package_size(object)
                    }
                }
                victims.drop_views(h, self);
            }
            let n = victims.members.len() as u32;
            (*self.count).fetch_add(n.into(), Ordering::SeqCst);
            (*self.bytes).fetch_add(bytes, Ordering::SeqCst);
            if !out.is_null() {
                out.write(n)
            }
            bytes
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m5_package_evict(idle: u32, out: *mut u32) -> u64 {
    unsafe { feo_m5_eviction.evict(idle, out) }
}
fn sweep_idle(
    now: u32,
    last: u32,
    enabled: bool,
    level: i32,
    pressure: i32,
    budget: i32,
) -> Option<u32> {
    let urgent = level != 0 && pressure >= level || budget >= 1;
    if !enabled && !urgent || last != 0 && now >= last && now - last < 100 {
        return None;
    }
    Some(if level != 0 && pressure >= 2 || budget >= 3 {
        50
    } else {
        300
    })
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m5_package_sweep() {
    unsafe {
        let e = &feo_m5_eviction;
        let working_set = || metal!(*feo_m5_stand_host.device,c"recommendedMaxWorkingSetSize";u64);
        if *e.enabled < 0 {
            let value = getenv(c"DM_NVN_TEX_EVICT_IDLE".as_ptr());
            let explicit = !value.is_null() && *value != 0;
            *e.enabled = i32::from(if explicit {
                atoi(value) > 0
            } else {
                (1..6u64 << 30).contains(&working_set())
            });
            if *e.enabled != 0 {
                let reason = if explicit {
                    c"DM_NVN_TEX_EVICT_IDLE"
                } else {
                    c"Metal's working set under 6 GB"
                };
                dm_log(c"[dm] [nvn-mtl] uploaded textures nothing used for %d s are freed every %d s, not only at memory pressure (%s)".as_ptr(),30i32,10i32,reason.as_ptr());
            }
        }
        let now = *feo_m5_targets.now;
        let level = (e.level)();
        let pressure = (*e.pressure).load(Ordering::Relaxed);
        let budget = if level != 0 {
            res_budget_pressure((e.allocated)(), working_set())
        } else {
            0
        };
        let enabled = *e.enabled != 0;
        let Some(idle) = sweep_idle(now, *e.sweep_last, enabled, level, pressure, budget) else {
            return;
        };
        *e.sweep_last = now;
        let start = clock_gettime_nsec_np(8);
        let mut n = 0;
        let bytes = e.evict(idle, &mut n);
        if n == 0 {
            return;
        }
        let (count, amount) = if enabled {
            (e.sweeps, e.swept)
        } else {
            (e.trims, e.freed)
        };
        (*count).fetch_add(if enabled { n.into() } else { 1 }, Ordering::SeqCst);
        (*amount).fetch_add(bytes, Ordering::SeqCst);
        let messages = &mut (*e.messages)[usize::from(enabled)];
        if *messages >= 8 {
            return;
        }
        *messages += 1;
        let elapsed = clock_gettime_nsec_np(8).wrapping_sub(start) as f64 / 1e6;
        let total = (*amount).load(Ordering::SeqCst) >> 20;
        if enabled {
            dm_log(c"[dm] [nvn-mtl] [mem] idle uploaded textures freed: %u, %llu MB, %.1f ms (in all %llu, %llu MB)".as_ptr(),
                n,bytes>>20,elapsed,(*count).load(Ordering::SeqCst),total);
        } else {
            dm_log(c"[dm] [nvn-mtl] [mem] memory pressure sweep: idle uploaded textures freed: %u, %llu MB, %.1f ms (pressure freed %llu MB in all)".as_ptr(),n,bytes>>20,elapsed,total);
        }
    }
}

#[repr(C)]
struct Alias {
    pool: u64,
    offset: i64,
    desc: TexDesc,
}
#[repr(C)]
struct Depth {
    keys: *mut Map,
    locations: *mut Map,
    generation: *mut u64,
    serial: u64,
    seen: u64,
    read: i32,
}
unsafe extern "C" {
    #[link_name = "tex_alias_key"]
    fn alias_words(t: *const core::ffi::c_void) -> AliasWords;
    fn tex_cpu_written(t: *const core::ffi::c_void) -> i32;
}
impl Depth {
    // The location key is the 16-byte prefix of the canonical alias key.
    // A shader can see an attachment through a second description of the
    // same storage. Count either lookup as a read on subsequent draws.
    unsafe fn query(&mut self, key: &Alias, note: bool) -> bool {
        let bytes = ptr::from_ref(key).cast::<u8>();
        let mut changed = false;
        for map in [self.keys, self.locations] {
            if map == self.locations && key.pool == 0 {
                continue;
            }
            unsafe {
                if !nvn_hm_get(map, bytes).is_null() {
                    if !note {
                        return true;
                    }
                } else if note {
                    nvn_hm_put(map, bytes, ptr::without_provenance_mut(1));
                    changed = true;
                }
            }
        }
        if changed {
            unsafe { *self.generation = (*self.generation).wrapping_add(1) }
        }
        false
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m5_pool_depth(state: &mut Depth, t: &Texture, note: i32) -> i32 {
    unsafe {
        if note != 0 {
            if matches!(t.desc.format, 0x31..=0x36) {
                state.query(&tex_alias_key(core::ptr::from_ref(t).cast()), true);
            }
        } else if state.serial != t.serial || state.seen != *state.generation {
            state.read = state
                .query(&tex_alias_key(core::ptr::from_ref(t).cast()), false)
                .into();
            state.serial = t.serial;
            state.seen = *state.generation;
        }
        state.read
    }
}

#[repr(C)]
struct TextureViews {
    pixel_class: unsafe extern "C-unwind" fn(usize) -> i32,
    view_format: unsafe extern "C-unwind" fn(usize, i32) -> usize,
    release: unsafe extern "C-unwind" fn(Obj),
    dummy: unsafe extern "C-unwind" fn(i32) -> u64,
}
unsafe extern "C-unwind" {
    static feo_m5_texture_views: TextureViews;
}
#[repr(C)]
#[derive(Clone, Copy)]
struct Range {
    first: usize,
    count: usize,
}
impl TextureViews {
    unsafe fn buffer(&self, r: *mut Registration, texture: Obj, class: i32, rid: *mut u64) -> Obj {
        unsafe {
            let base = metal!(texture,c"pixelFormat";usize);
            if (self.pixel_class)(base) == class {
                return texture;
            }
            let format = (self.view_format)(base, class);
            if (self.pixel_class)(format) != class {
                return ptr::null_mut();
            }
            let mut root = texture;
            loop {
                let parent = metal!(root,c"parentTexture";Obj);
                if parent.is_null() {
                    break;
                }
                root = parent
            }
            let old = (*r).alternate[4];
            if !old.is_null() && (*r).origins[4] == root {
                rid.write((*r).alternates[4]);
                return old;
            }
            let one = Range { first: 0, count: 1 };
            let swizzle = metal!(texture,c"swizzle";Channels);
            let view = metal!(root,c"newTextureViewWithPixelFormat:textureType:levels:slices:swizzle:",
                usize=>format,usize=>BUFFER as usize,Range=>one,Range=>one,Channels=>swizzle;Obj);
            if view.is_null() {
                return view;
            }
            if !old.is_null() {
                (self.release)(old);
                objc_release(old)
            }
            // newTextureView... transfers one retain directly into palt[4].
            (*r).alternate[4] = view;
            (*r).origins[4] = root;
            (*r).alternates[4] = metal!(view,c"gpuResourceID";u64);
            rid.write((*r).alternates[4]);
            view
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m5_buffer_view(
    r: *mut Registration,
    t: Obj,
    class: i32,
    rid: *mut u64,
) -> Obj {
    unsafe { feo_m5_texture_views.buffer(r, t, class, rid) }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m5_deferred(
    r: &Registration,
    kind: i32,
    class: i32,
    lead: *mut u32,
) -> u64 {
    if kind != BUFFER || r.texture.desc.target != TARGET_BUFFER {
        return 0;
    }
    let fmt = if r.has_view != 0 && r.view_flags & 4 != 0 {
        i32::from(r.view_format)
    } else {
        r.texture.desc.format
    };
    unsafe {
        let mut pixel = 0;
        if nvn_fmt_to_mtl(fmt, &mut pixel, ptr::null_mut()) == 0
            || pixel == 0
            || (feo_m5_texture_views.pixel_class)(pixel as usize) != class
        {
            return 0;
        }
        let rid = (feo_m5_texture_views.dummy)(class);
        if rid != 0 && !lead.is_null() {
            lead.write(0)
        }
        rid
    }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m5_eager(r: &Registration, kind: i32) -> i32 {
    // A single-level sparse atlas has no mip tail for a stand-in. Its
    // first sample may be baked into a persistent render target.
    let t = &r.texture;
    let d = &t.desc;
    unsafe {
        let h = &feo_m5_pool_host;
        if *h.over == 0
            || kind != 2
            || r.evicted != 0
            || d.levels > 1
            || d.samples > 1
            || t.pool.is_null()
            || (h.sparse)(t.pool) == 0
            || matches!(d.format, 0x31..=0x36)
            || d.flags & 11 != 0
            || !matches!(r.target(), 1 | 7)
            || !(1..=16 << 20).contains(&t.layout.size)
            || (h.storage)(t) == 0
        {
            return 0;
        }
        if !matches!(d.format,0x41..=0x50|0x79..=0x94)
            && t.has_layout == 0
            && tex_cpu_written(core::ptr::from_ref(t).cast()) == 0
        {
            return 0;
        }
        let working = metal!(*feo_m5_stand_host.device,c"recommendedMaxWorkingSetSize";u64);
        if res_budget_pressure((feo_m5_eviction.allocated)(), working) >= 1 {
            return 0;
        }
        nvn_sparse_mapped(t.pool, t.memory as u64, t.layout.size)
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
