// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! The memory pressure, restop and GPU failure reports. Collect references
//! under their owner's lock. Retain every named base texture once until the
//! report has consumed all descriptors, heap groups and deferred releases.
use super::*;
use std::{
    collections::{HashMap, HashSet},
    fmt::Write as _,
    mem::MaybeUninit,
};

const NO_ACCESS: u32 = 1;
const COMPRESSIBLE: u32 = 128;
const VIRTUAL: u32 = 512;
const TILE: u64 = 65_536;
const SLAB: u64 = 16 * 16_384;
const HEAP: u64 = 64 << 20;

#[repr(C)]
struct Pool {
    lo: u64,
    hi: u64,
    backing: [MaybeUninit<u8>; 32],
    resident: i32,
    allocation: [MaybeUninit<u8>; 24],
    texture_reads: u32,
    other: u32,
    bytes: u64,
    flags: u32,
    skip: i32,
}
const _: () = assert!(
    size_of::<Pool>() == 104
        && std::mem::offset_of!(Pool, texture_reads) == 76
        && std::mem::offset_of!(Pool, bytes) == 88
);

#[repr(C)]
struct State {
    mu: Id,
    recycle: Id,
    sparse: Id,
    count: Int,
    pools: *mut *mut Pool,
    vbuf: Id,
    vtex: Id,
    heaps: Slot,
    slabs: Slot,
    recycled: *mut u32,
    recycled_bytes: Word,
    tiles: Word,
    units: Word,
    shared: Word,
    slots: Counter,
    arenas: Counter,
    arena_bytes: Counter,
    geometry: Counter,
    snapshots: Counter,
    edges: Counter,
    libs: Counter,
    lib_bytes: Counter,
}

#[repr(C)]
#[derive(Default)]
struct Meta {
    address: u64,
    bytes: u64,
    flags: u32,
    format: u32,
    kind: u8,
    sparse: u8,
}
unsafe extern "C" {
    #[link_name = "feo_m8_census_memory"]
    static MEMORY: State;
    fn os_unfair_lock_lock(lock: *mut u32);
    fn os_unfair_lock_unlock(lock: *mut u32);
    fn objc_autoreleasePoolPush() -> Id;
    fn objc_autoreleasePoolPop(pool: Id);
    fn feo_m8_census_gmem(pool: *const Pool) -> i32;
    fn feo_m8_census_touch(lo: u64, hi: u64) -> i32;
    fn vrange_overlaps(table: *const core::ffi::c_void, lo: u64, hi: u64) -> i32;
    fn pool_wired_bytes_locked(lo: u64, hi: u64) -> u64;
}
unsafe extern "C-unwind" {
    fn feo_m8_census_meta_get(texture: Id, meta: *mut Meta) -> i32;
    fn feo_m8_census_walk(ctx: Id);
}

struct Guard(Id);
impl Guard {
    unsafe fn take(lock: Id) -> Self {
        unsafe {
            os_unfair_lock_lock(lock.cast());
        }
        Self(lock)
    }
}
impl Drop for Guard {
    fn drop(&mut self) {
        unsafe { os_unfair_lock_unlock(self.0.cast()) }
    }
}

#[derive(Default, Copy, Clone, Debug, PartialEq, Eq)]
struct Tally {
    n: u64,
    bytes: u64,
}
impl Tally {
    fn note(&mut self, bytes: u64) {
        self.n += 1;
        self.bytes = self.bytes.wrapping_add(bytes);
    }
    fn mib(self) -> f64 {
        self.bytes as f64 / MIB
    }
    fn whole(self) -> u64 {
        self.bytes >> 20
    }
}

#[derive(Default)]
struct Spans(Vec<(u64, u64)>);
impl Spans {
    fn add(&mut self, address: u64, len: u64) {
        if address != 0 && len != 0 && self.0.try_reserve(1).is_ok() {
            self.0.push((address, address.saturating_add(len)));
        }
    }
    fn measure(&mut self, mut wired: impl FnMut(u64, u64) -> u64) -> (u64, u64) {
        let (mut end, mut total, mut held) = (0, 0, 0u64);
        for &(start, hi) in &self.0 {
            let lo = start.max(end);
            if hi > lo {
                total += hi - lo;
                held = held.wrapping_add(wired(lo, hi));
                end = hi;
            }
        }
        (total, held)
    }
    unsafe fn sizes(&mut self, physical: bool) -> (f64, f64) {
        if self.0.is_empty() {
            return (0., 0.);
        }
        self.0.sort_unstable();
        let (total, wired) = unsafe {
            if physical {
                let _guard = Guard::take(MEMORY.mu);
                self.measure(|lo, hi| pool_wired_bytes_locked(lo, hi))
            } else {
                self.measure(|_, _| 0)
            }
        };
        (total as f64 / MIB, wired as f64 / MIB)
    }
}
#[derive(Default)]
struct Bucket {
    gpu: Tally,
    fill: Tally,
    guest: Spans,
}
#[derive(Default)]
struct Backing {
    both: [Bucket; 3],
    single: [Bucket; 3],
    physical: Spans,
    sparse: Tally,
    zero_count: u64,
    zero: Spans,
    depth: Tally,
    depth_guest: u64,
    spares: Tally,
    host: Tally,
}

impl Backing {
    fn note(&mut self, m: &Meta, bytes: u64, format: usize) {
        let bin = if m.sparse != 0 {
            2
        } else if m.flags & NO_ACCESS != 0 {
            0
        } else if m.flags & VIRTUAL != 0 {
            2
        } else {
            1
        };
        if bytes > 0 && m.format == 53 && format == 260 {
            self.depth.note(bytes);
            self.depth_guest = self.depth_guest.wrapping_add(m.bytes);
        }
        match m.kind {
            1 | 2 => {
                let b = &mut self.both[bin];
                b.gpu.note(bytes);
                if m.kind == 1 {
                    b.fill.note(bytes);
                }
                b.guest.add(m.address, m.bytes);
                if bin < 2 {
                    self.physical.add(m.address, m.bytes);
                }
            }
            0 => {
                let b = &mut self.single[bin];
                b.gpu.note(bytes);
                b.guest.add(m.address, m.bytes);
            }
            3 => self.sparse.note(bytes),
            _ => {
                self.zero_count += 1;
                self.zero.add(m.address, m.bytes);
            }
        }
    }
    unsafe fn report(&mut self, why: Text) {
        unsafe {
            let (guest, wire) = self.physical.sizes(true);
            let (zero, _) = self.zero.sizes(false);
            let [a, b, c] = &mut self.both;
            let (ga, wa) = a.guest.sizes(true);
            let (gb, wb) = b.guest.sizes(true);
            let (gc, _) = c.guest.sizes(false);
            log!(
                "%s census: double-held textures (guest + Metal): CPU_NO_ACCESS %llu (Metal %.1f MB, guest %.1f MB, wired %.1f MB; init-fill %llu, %.1f MB); CPU-visible %llu (Metal %.1f MB, guest %.1f MB, wired %.1f MB; init-fill %llu, %.1f MB); virtual/sparse whole %llu (Metal %.1f MB, guest %.1f MB); total %llu (Metal %.1f MB, guest %.1f MB, wired %.1f MB)",
                why,
                a.gpu.n,
                a.gpu.mib(),
                ga,
                wa,
                a.fill.n,
                a.fill.mib(),
                b.gpu.n,
                b.gpu.mib(),
                gb,
                wb,
                b.fill.n,
                b.fill.mib(),
                c.gpu.n,
                c.gpu.mib(),
                gc,
                a.gpu.n + b.gpu.n + c.gpu.n,
                a.gpu.mib() + b.gpu.mib() + c.gpu.mib(),
                guest + gc,
                wire
            );
            let [a, b, c] = &mut self.single;
            let (ga, wa) = a.guest.sizes(true);
            let (gb, wb) = b.guest.sizes(true);
            let (gc, _) = c.guest.sizes(false);
            let (heaps, live, shared) = {
                let _lock = Lock::take(MEMORY.sparse);
                let count = send!(*MEMORY.heaps,c"count";u64) + send!(*MEMORY.slabs,c"count";u64);
                (
                    count,
                    *MEMORY.tiles * TILE + *MEMORY.units * SLAB,
                    *MEMORY.shared * TILE,
                )
            };
            log!(
                "%s census: single-stored textures: GPU-only CPU_NO_ACCESS %llu (Metal %.1f MB, guest %.1f MB, wired %.1f MB); GPU-only CPU-visible %llu (Metal %.1f MB, guest %.1f MB, wired %.1f MB); GPU-only virtual/sparse %llu (Metal %.1f MB, guest %.1f MB); placement sparse %llu (meta %.1f MB; %llu heaps %.1f MB, live tiles %.1f MB, shared %.1f MB); zero-copy linear/buffer %llu (guest %.1f MB); D24S8->D32F_S8 %llu (Metal %.1f MB vs guest %.1f MB)",
                why,
                a.gpu.n,
                a.gpu.mib(),
                ga,
                wa,
                b.gpu.n,
                b.gpu.mib(),
                gb,
                wb,
                c.gpu.n,
                c.gpu.mib(),
                gc,
                self.sparse.n,
                self.sparse.mib(),
                heaps,
                (heaps * HEAP) as f64 / MIB,
                live as f64 / MIB,
                shared as f64 / MIB,
                self.zero_count,
                zero,
                self.depth.n,
                self.depth.mib(),
                self.depth_guest as f64 / MIB
            );
            let (n, bytes) = {
                let _guard = Guard::take(MEMORY.recycle);
                (*MEMORY.recycled, *MEMORY.recycled_bytes)
            };
            let read = |c: Counter| (*c).load(Relaxed);
            log!(
                "%s census: host extras: waiting recycled heaps %u (%.1f MB); packaged spares %llu (%.1f MB); upload staging slots %.1f MB; arena blocks %llu (%.1f MB); geometry scratch %.1f MB; host-internal textures %llu (%.1f MB) + present snapshots %.1f MB; edge snapshots %.1f MB; shader library data %llu (%.1f MB)",
                why,
                n,
                bytes as f64 / MIB,
                self.spares.n,
                self.spares.mib(),
                read(MEMORY.slots) as f64 / MIB,
                read(MEMORY.arenas),
                read(MEMORY.arena_bytes) as f64 / MIB,
                read(MEMORY.geometry) as f64 / MIB,
                self.host.n,
                self.host.mib(),
                read(MEMORY.snapshots) as f64 / MIB,
                read(MEMORY.edges) as f64 / MIB,
                read(MEMORY.libs),
                read(MEMORY.lib_bytes) as f64 / MIB
            );
        }
    }
}

#[derive(Default)]
struct Pools {
    usage: [Tally; 4],
    direct: Tally,
    mapped: Tally,
    other: Tally,
    absent: Tally,
    virtual_pool: Tally,
    normal: Tally,
    reasons: [Tally; 4],
    inaccessible: Tally,
    compressed: Tally,
}
impl Pools {
    fn add(&mut self, p: &Pool, reason: impl FnOnce() -> Option<usize>) {
        let span = p.hi.wrapping_sub(p.lo);
        let n = usize::from(p.texture_reads > 0) + 2 * usize::from(p.other > 0);
        self.usage[n].note(span);
        if p.resident == 0 {
            self.absent.note(span);
            return;
        }
        let bytes = if p.bytes == 0 { span } else { p.bytes };
        if p.other != 0 {
            self.direct.note(bytes);
        } else if let Some(index) = reason() {
            self.mapped.note(bytes);
            if p.flags & VIRTUAL != 0 {
                self.virtual_pool.note(bytes);
            } else {
                self.normal.note(bytes);
            }
            self.reasons[index].note(bytes);
            if p.flags & NO_ACCESS != 0 {
                self.inaccessible.note(bytes);
            }
            if p.flags & COMPRESSIBLE != 0 {
                self.compressed.note(bytes);
            }
        } else {
            self.other.note(bytes);
        }
    }
    unsafe fn collect() -> Self {
        let mut result = Self::default();
        unsafe {
            let _guard = Guard::take(MEMORY.mu);
            for i in 0..*MEMORY.count {
                let p = &*(*MEMORY.pools).add(i as usize);
                result.add(p, || {
                    if feo_m8_census_gmem(p) == 0 {
                        None
                    } else if vrange_overlaps(MEMORY.vbuf, p.lo, p.hi) != 0 {
                        Some(0)
                    } else if feo_m8_census_touch(p.lo, p.hi) != 0 {
                        Some(1)
                    } else if vrange_overlaps(MEMORY.vtex, p.lo, p.hi) != 0 {
                        Some(2)
                    } else {
                        Some(3)
                    }
                });
            }
        }
        result
    }
    unsafe fn report(&self, why: Text) {
        unsafe {
            let [none, tx, other, both] = self.usage;
            log!(
                "%s census: memory pools looked up only by texture uploads %llu, %llu MB; by other uses only %llu, %llu MB; by both %llu, %llu MB; by nothing %llu, %llu MB",
                why,
                tx.n,
                tx.whole(),
                other.n,
                other.whole(),
                both.n,
                both.whole(),
                none.n,
                none.whole()
            );
            log!(
                "%s census: resident memory pools: direct %llu (%llu MB); gmem_map-only %llu (%llu MB); other %llu (%llu MB); non-resident %llu (%llu MB)",
                why,
                self.direct.n,
                self.direct.whole(),
                self.mapped.n,
                self.mapped.whole(),
                self.other.n,
                self.other.whole(),
                self.absent.n,
                self.absent.whole()
            );
            if self.mapped.n != 0 {
                let [vb, touch, tex, empty] = self.reasons;
                log!(
                    "%s census: gmem_map-only pools: virtual %llu (%llu MB), ordinary %llu (%llu MB); by reason: vbuf %llu (%llu MB), vtouch %llu (%llu MB), partial-vtex %llu (%llu MB), no-vtex %llu (%llu MB); flags: CPU_NO_ACCESS %llu (%llu MB), COMPRESSIBLE %llu (%llu MB)",
                    why,
                    self.virtual_pool.n,
                    self.virtual_pool.whole(),
                    self.normal.n,
                    self.normal.whole(),
                    vb.n,
                    vb.whole(),
                    touch.n,
                    touch.whole(),
                    tex.n,
                    tex.whole(),
                    empty.n,
                    empty.whole(),
                    self.inaccessible.n,
                    self.inaccessible.whole(),
                    self.compressed.n,
                    self.compressed.whole()
                );
            }
        }
    }
}

struct Group {
    flags: u64,
    textures: HashSet<Id>,
}
#[derive(Default)]
struct Duplicates {
    addresses: u64,
    textures: u64,
    bytes: u64,
    naive: u64,
}
unsafe fn heap_size(heap: Id) -> u64 {
    unsafe {
        let size = send!(heap,c"allocatedSize";u64);
        if size == 0 {
            send!(heap,c"size";u64)
        } else {
            size
        }
    }
}
impl Group {
    unsafe fn accumulate(&self, dup: &mut Duplicates) -> u64 {
        let mut heaps = HashSet::new();
        let (mut sum, mut max, mut total, mut raw, mut max_raw) = (0, 0, 0, 0, 0);
        unsafe {
            for &t in &self.textures {
                let allocated = send!(t,c"allocatedSize";u64);
                total += allocated;
                let size = if send!(t,c"buffer";Id).is_null() {
                    allocated
                } else {
                    0
                };
                raw += size;
                max_raw = max_raw.max(size);
                let heap = send!(t,c"heap";Id);
                let z = if heap.is_null() {
                    size
                } else if heaps.insert(heap) {
                    heap_size(heap)
                } else {
                    0
                };
                sum += z;
                max = max.max(z);
            }
        }
        dup.addresses += 1;
        dup.textures += self.textures.len() as u64 - 1;
        dup.bytes += sum - max;
        dup.naive += raw - max_raw;
        total
    }
    unsafe fn report(&self, why: Text, index: usize) {
        unsafe {
            let mut text = String::with_capacity(768);
            for &t in &self.textures {
                if text.len() >= 699 {
                    break;
                }
                if !text.is_empty() {
                    text.push(' ');
                }
                let usage = send!(t,c"usage";usize);
                write!(
                    text,
                    "[fmt {} {}x{}x{} type {} mips {} slices {} usage {}{:x} {} KB]",
                    send!(t,c"pixelFormat";usize),
                    send!(t,c"width";usize),
                    send!(t,c"height";usize),
                    send!(t,c"depth";usize),
                    send!(t,c"textureType";usize),
                    send!(t,c"mipmapLevelCount";usize),
                    send!(t,c"arrayLength";usize),
                    if usage == 0 { "" } else { "0x" },
                    usage,
                    send!(t,c"allocatedSize";u64) >> 10
                )
                .unwrap();
            }
            text.truncate(699);
            text.push('\0');
            log!(
                "%s census: shared storage group %lu (%lu textures, texture flags %#llx, pool flags %#llx): %s",
                why,
                index,
                self.textures.len(),
                self.flags & 0xffff_ffff,
                self.flags >> 32,
                text.as_ptr()
            );
        }
    }
}

const PRIMARY: u8 = 1;
const SPARE: u8 = 2;
const LIVE: u8 = 4;
const RETIRED: u8 = 8;
const DEFERRED: u8 = 16;
struct Name {
    _keep: Owned,
    tags: u8,
}
#[derive(Default)]
struct Report {
    names: HashMap<Id, Name>,
    groups: HashMap<Id, Group>,
    seen_heaps: HashSet<Id>,
    descriptors: u64,
    retired: u64,
    small: [[Tally; 2]; 2],
    named: [Tally; 4],
    buffers: Tally,
    formats: Vec<(usize, Tally)>,
    backing: Backing,
}
impl Report {
    fn format(&mut self, pf: usize, z: u64) {
        if let Some((_, t)) = self.formats.iter_mut().find(|entry| entry.0 == pf) {
            t.note(z);
        } else if self.formats.len() < 24 {
            self.formats.push((pf, Tally { n: 1, bytes: z }));
        }
    }
    fn format_line(&mut self) -> String {
        // Retain the original tie order for formats with the same size.
        for i in 0..self.formats.len() {
            for j in i + 1..self.formats.len() {
                if self.formats[j].1.bytes > self.formats[i].1.bytes {
                    self.formats.swap(i, j);
                }
            }
        }
        let mut text = String::with_capacity(900);
        for &(pf, t) in self.formats.iter().take(12) {
            if !text.is_empty() {
                text.push_str("; ");
            }
            write!(text, "{}: {}, {} MB", pf, t.n, t.whole()).unwrap();
        }
        if text.is_empty() {
            text.push_str("none");
        }
        text.truncate(899);
        text.push('\0');
        text
    }
    unsafe fn finish(&mut self, why: Text) {
        let mut dup = Duplicates::default();
        unsafe {
            let mut groups: Vec<_> = self
                .groups
                .values()
                .filter(|g| g.textures.len() > 1)
                .map(|g| (g.accumulate(&mut dup), g))
                .collect();
            groups.sort_unstable_by_key(|g| std::cmp::Reverse(g.0));
            for (i, (_, group)) in groups.iter().take(8).enumerate() {
                group.report(why, i);
            }
            let [named, retired, waiting, none] = self.named;
            log!(
                "%s census: textures named by serials, sharing or live descriptors' views %llu, %llu MB; only by retired descriptors' views %llu, %llu MB; only in the deferred-release queue %llu, %llu MB; named by nothing %llu, %llu MB; buffers %llu, %llu MB; descriptors %llu (%llu retired); storage addresses with several Metal textures %llu (%llu extra textures, %llu MB beyond each address's largest allocation, a heap counted once; %llu MB by each texture's own size)",
                why,
                named.n,
                named.whole(),
                retired.n,
                retired.whole(),
                waiting.n,
                waiting.whole(),
                none.n,
                none.whole(),
                self.buffers.n,
                self.buffers.whole(),
                self.descriptors,
                self.retired,
                dup.addresses,
                dup.textures,
                dup.bytes >> 20,
                dup.naive >> 20
            );
            log!(
                "%s census: textures by Metal format: %s",
                why,
                self.format_line().as_ptr()
            );
            let [[bp, bs], [tp, ts]] = self.small;
            log!(
                "%s census: residency objects of 64 KB or less: buffers shared %llu (%llu KB), private %llu (%llu KB); textures shared %llu (%llu KB), private %llu (%llu KB)",
                why,
                bs.n,
                bs.bytes >> 10,
                bp.n,
                bp.bytes >> 10,
                ts.n,
                ts.bytes >> 10,
                tp.n,
                tp.bytes >> 10
            );
            Pools::collect().report(why);
            self.backing.report(why);
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m8_census_descriptor(ctx: Id, retired: i32) {
    unsafe {
        let report = &mut *ctx.cast::<Report>();
        report.descriptors += 1;
        report.retired += retired as u64;
    }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m8_census_named(ctx: Id, t: Id, kind: u32, key: Id, flags: u64) {
    unsafe {
        let report = &mut *ctx.cast::<Report>();
        let entry = report.names.entry(t).or_insert_with(|| Name {
            _keep: Owned(objc_retain(t)),
            tags: 0,
        });
        entry.tags |= 1 << kind;
        if !key.is_null() {
            report
                .groups
                .entry(key)
                .or_insert_with(|| Group {
                    flags,
                    textures: HashSet::new(),
                })
                .textures
                .insert(t);
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m8_census_resident(ctx: Id, t: Id, bytes: u64, texture: i32) {
    unsafe {
        let report = &mut *ctx.cast::<Report>();
        if bytes <= 65_536 {
            let shared = send!(t,c"storageMode";usize) == 0;
            report.small[texture as usize][shared as usize].note(bytes);
        }
        if texture == 0 {
            report.buffers.note(bytes);
            return;
        }
        if !send!(t,c"parentTexture";Id).is_null() {
            return;
        }
        let format = send!(t,c"pixelFormat";usize);
        report.format(format, bytes);
        let tags = report.names.get(&t).map_or(0, |n| n.tags);
        let bucket = if tags & (PRIMARY | SPARE | LIVE) != 0 {
            0
        } else if tags & RETIRED != 0 {
            1
        } else if tags & DEFERRED != 0 {
            2
        } else {
            3
        };
        report.named[bucket].note(bytes);
        let z = if !send!(t,c"buffer";Id).is_null() {
            0
        } else if send!(t,c"isSparse";bool) {
            bytes
        } else {
            let heap = send!(t,c"heap";Id);
            if heap.is_null() {
                bytes
            } else if report.seen_heaps.insert(heap) {
                heap_size(heap)
            } else {
                0
            }
        };
        let mut meta = Meta::default();
        if tags & SPARE != 0 && tags & PRIMARY == 0 {
            report.backing.spares.note(z);
        } else if feo_m8_census_meta_get(t, &mut meta) == 0 {
            report.backing.host.note(z);
        } else {
            report.backing.note(&meta, z, format);
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn mem_census(why: Text) {
    unsafe {
        let pool = objc_autoreleasePoolPush();
        let mut report = Report::default();
        feo_m8_census_walk((&raw mut report).cast());
        report.finish(why);
        drop(report);
        objc_autoreleasePoolPop(pool);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    #[repr(C)]
    struct Reference {
        ranges: *mut c_void,
        count: usize,
        capacity: usize,
    }

    unsafe extern "C" {
        fn census_rvec_add(reference: *mut Reference, address: u64, len: u64);
        fn census_rvec_sum(
            reference: *mut Reference,
            physical: i32,
            guest: *mut u64,
            wired: *mut u64,
        );
        fn free(p: Id);
    }
    #[unsafe(export_name = "pool_wired_bytes_locked")]
    extern "C" fn wired(lo: u64, hi: u64) -> u64 {
        hi.saturating_sub(lo.max(13_331)) / 3
    }
    #[test]
    fn overlapping_storage_and_wired_ranges() {
        let mut seed = 821u64;
        for round in 0..1024 {
            let mut spans = Spans::default();
            let mut compare = Reference::default();
            for i in 0..round % 119 {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                let address = match i % 29 {
                    0 => 0,
                    1 => u64::MAX - 239,
                    _ => seed % 100_003,
                };
                let len = (seed >> 32) % 2049;
                spans.add(address, len);
                unsafe {
                    census_rvec_add(&mut compare, address, len);
                }
            }
            let (mut total, mut held) = (0, 0);
            unsafe {
                census_rvec_sum(&mut compare, 1, &mut total, &mut held);
                free(compare.ranges);
            }
            spans.0.sort_unstable();
            assert_eq!(spans.measure(|lo, hi| wired(lo, hi)), (total, held));
        }
    }
    #[test]
    fn pool_lookup_and_residency_are_counted_independently() {
        let mut stats = Pools::default();
        for i in 0u64..4096 {
            let p = Pool {
                lo: i,
                hi: i + 123,
                backing: [MaybeUninit::uninit(); 32],
                resident: (i & 1) as i32,
                allocation: [MaybeUninit::uninit(); 24],
                texture_reads: ((i >> 1) & 1) as u32,
                other: ((i >> 2) & 1) as u32,
                bytes: if i & 8 == 0 { 0 } else { 321 },
                flags: if i & 16 == 0 {
                    VIRTUAL | COMPRESSIBLE
                } else {
                    NO_ACCESS
                },
                skip: 0,
            };
            stats.add(&p, || {
                if i & 32 == 0 {
                    None
                } else {
                    Some(((i >> 6) & 3) as usize)
                }
            });
        }
        assert_eq!(
            stats.usage,
            [Tally {
                n: 1024,
                bytes: 1024 * 123
            }; 4]
        );
        assert_eq!(
            stats.direct,
            Tally {
                n: 1024,
                bytes: 512 * (123 + 321)
            }
        );
        assert_eq!(
            stats.absent,
            Tally {
                n: 2048,
                bytes: 2048 * 123
            }
        );
        assert_eq!(stats.other, stats.mapped);
        assert_eq!(stats.virtual_pool, stats.compressed);
        assert_eq!(stats.normal, stats.inaccessible);
        assert_eq!(
            stats.reasons,
            [Tally {
                n: 128,
                bytes: 64 * (123 + 321)
            }; 4]
        );
    }
}
