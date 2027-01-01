// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Index conversion for Metal replay. The caller owns the serialized replay
//! caches and frame arena. No Rust references or Metal objects are retained.
//! Jobs go straight into the mapped, submission-scoped arena, where the
//! corresponding MSL kernels consume them without a CPU readback.

use core::{ffi::c_void, mem::MaybeUninit, ptr, slice};

const IXC_MAX: usize = 128;
const IXC_CAP: usize = 3 * 16384;
const WIDE_MAX: usize = 256;
const TRST_MAX: usize = 256;
const NO_RESTART: u64 = u64::MAX;

#[repr(C)]
struct Draw {
    prim: i32,
    first: i32,
    count: i32,
    instances: i32,
    base_instance: i32,
    ind: u64,
    mdi_count: u64,
    mdi_index: i32,
    pad: MaybeUninit<i32>,
}

#[repr(C)]
struct Indexed {
    prim: i32,
    ty: i32,
    count: i32,
    base: i32,
    base_instance: i32,
    instances: i32,
    ibuf: u64,
    ind: u64,
    mdi_count: u64,
    mdi_index: i32,
    pad: MaybeUninit<i32>,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Restart {
    on: u32,
    index: u32,
}

impl Restart {
    fn marker(self) -> u64 {
        if self.on != 0 {
            self.index.into()
        } else {
            NO_RESTART
        }
    }
}

#[repr(C)]
struct Arena {
    off: usize,
    cpu: *mut u8,
    gpu: u64,
}

impl Arena {
    // The caller sizes each arena reservation before writing to it. The GPU
    // buffer is not initialized until these stores.
    unsafe fn write<T>(&self, offset: usize, record: T) -> u64 {
        unsafe { self.cpu.add(offset).cast::<T>().write_unaligned(record) };
        self.gpu.wrapping_add(offset as u64)
    }
}

unsafe extern "C" {
    fn nvn_sparse_backing_span(addr: u64, size: u64) -> u64;
    fn nvn_vpool_mapped_span(addr: u64) -> u64;
    fn mtl_addr_known(addr: u64, len: u64) -> i32;
    fn feo_op_next(cursor: *mut Cursor, handles: *const u64, count: i32) -> Command;
}

// These callbacks may enter Objective-C. The driver retains the encoder,
// argument table and pipelines during each conversion.
unsafe extern "C-unwind" {
    fn mtl_gpu_addr(
        addr: u64,
        len: u64,
        buffer: *mut *mut c_void,
        offset: *mut u64,
        gpu: *mut u64,
    ) -> i32;
    fn feo_ix_big(ib: u64) -> i32;
    fn feo_ix_pending(addr: u64, len: u64) -> i32;
    fn feo_ix_shared(entry: *mut Indirect);
    fn feo_ix_source(addr: u64, gpu: *mut u64, len: *mut u64) -> i32;
    fn feo_ix_encode(enc: *const c_void, gpu: u64, kind: i32, groups: usize, width: usize);
    fn feo_ix_expanded(prim: i32, width: i32);
    fn feo_ix_arena(size: usize) -> Arena;
    fn feo_ix_cpu(draw: *const Indexed) -> i32;
    fn feo_ix_gpu(addr: u64, len: u64, gpu: *mut u64) -> i32;
    fn feo_ix_contiguous(addr: u64, len: *mut u64) -> i32;
    fn feo_ix_version() -> Version;
}

fn gpu_address(addr: u64, len: u64) -> Option<u64> {
    let (mut buf, mut off, mut gpu) = (ptr::null_mut(), 0, 0);
    (unsafe { mtl_gpu_addr(addr, len, &mut buf, &mut off, &mut gpu) } != 0).then_some(gpu)
}

#[repr(C)]
#[derive(Default)]
struct Indirect {
    record: u64,
    ibuf: u64,
    prim: i32,
    ty: i32,
    args: u64,
    indices: u64,
    len: u32,
}

#[repr(C)]
struct ArrayJob {
    record: u64,
    args: u64,
    prim: u32,
    capacity: u32,
}

#[repr(C)]
struct ElementJob {
    record: u64,
    source: u64,
    dst: u64,
    args: u64,
    prim: u32,
    width: u32,
    len: u32,
    capacity: u32,
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn ixc_wanted(draw: *const Draw, indexed: *const Indexed) -> i32 {
    if let Some(d) = unsafe { draw.as_ref() } {
        return (d.ind != 0 && matches!(d.prim, 6 | 7)).into();
    }
    let d = unsafe { &*indexed };
    (d.ind != 0
        && d.prim != 8
        && (matches!(d.prim, 6 | 7) || d.ty == 0)
        && unsafe { feo_ix_big(d.ibuf) } == 0)
        .into()
}

// Rust and the replay loops share the same dense insertion order. A lookup
// with insert=0 never changes a cached record, including failed conversions.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_ix_lookup(
    entries: *mut Indirect,
    n: &mut i32,
    draw: *const Draw,
    indexed: *const Indexed,
    insert: i32,
) -> *const Indirect {
    let (record, ibuf, prim, ty) = if let Some(d) = unsafe { draw.as_ref() } {
        (d.ind, 0, d.prim, -1)
    } else {
        let d = unsafe { &*indexed };
        (d.ind, d.ibuf, d.prim, d.ty)
    };
    let count = *n as usize;
    for e in unsafe { slice::from_raw_parts(entries, count) } {
        if (e.record, e.ibuf, e.prim, e.ty) == (record, ibuf, prim, ty) {
            return e;
        }
    }
    if insert == 0 || count >= IXC_MAX {
        return ptr::null();
    }
    let slot = unsafe { entries.add(count) };
    unsafe {
        slot.write(Indirect {
            record,
            ibuf,
            prim,
            ty,
            ..Default::default()
        })
    };
    *n += 1;
    slot
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_ix_indirect(
    entries: *mut Indirect,
    n: i32,
    args: Arena,
    encoder: *const c_void,
) {
    // Each draw owns a 32-byte argument block. Compact the arrays jobs in
    // the tail and issue a single dispatch for all of them.
    let table = n as usize * 32;
    let mut arrays = 0;
    for (i, e) in unsafe { slice::from_raw_parts_mut(entries, n as usize) }
        .iter_mut()
        .enumerate()
    {
        e.args = 0;
        let Some(record) = gpu_address(e.record, if e.ty < 0 { 16 } else { 20 }) else {
            continue;
        };
        let address = args.gpu.wrapping_add(32 * i as u64);
        if e.ty < 0 {
            unsafe { feo_ix_shared(e) };
            let job = ArrayJob {
                record,
                args: address,
                prim: e.prim as u32,
                capacity: e.len / 4,
            };
            unsafe { args.write(table + arrays * size_of::<ArrayJob>(), job) };
            arrays += 1;
            e.args = address;
        } else {
            let (mut source, mut len) = (0, 0);
            if unsafe { feo_ix_source(e.ibuf, &mut source, &mut len) } == 0 {
                continue;
            }
            let output = unsafe { feo_ix_arena(IXC_CAP * 4 + size_of::<ElementJob>()) };
            let width = match e.ty {
                0 => 1,
                1 => 2,
                _ => 4,
            };
            let job = ElementJob {
                record,
                source,
                dst: output.gpu,
                args: address,
                prim: e.prim as u32,
                width,
                len: len.min(u32::MAX.into()) as u32,
                capacity: IXC_CAP as u32,
            };
            let gpu = unsafe { output.write(IXC_CAP * 4, job) };
            unsafe { feo_ix_encode(encoder, gpu, 1, IXC_CAP / 64, 64) };
            e.indices = output.gpu;
            e.len = (IXC_CAP * 4) as u32;
            e.args = address;
            unsafe { feo_ix_expanded(e.prim, width as i32) };
        }
    }
    if arrays != 0 {
        unsafe { feo_ix_encode(encoder, args.gpu.wrapping_add(table as u64), 0, arrays, 1) };
    }
}

// 8-bit GPU-written indices must be widened after the last pending write.
// Adapted from MacNativeGames' widen_u8_gpu (ly05010419, MIT).
#[repr(C)]
struct Wide {
    ibuf: u64,
    count: i32,
    gpu: u64,
}

#[repr(C)]
struct WideJob {
    source: u64,
    dst: u64,
    count: u32,
    shift: u32,
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_ix_wide_wanted(d: &Indexed, restart: Restart) -> i32 {
    if d.ind != 0
        || d.ty != 0
        || matches!(d.prim, 6..=8)
        || d.count <= 0
        || (d.prim == 4 && restart.on != 0 && restart.index < 256)
    {
        return 0;
    }
    i32::from(unsafe { feo_ix_pending(d.ibuf, d.count as u64) } != 0)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_ix_wide_lookup(
    entries: *mut Wide,
    n: &mut i32,
    d: &Indexed,
    insert: i32,
) -> *const Wide {
    let count = *n as usize;
    for e in unsafe { slice::from_raw_parts(entries, count) } {
        if e.ibuf == d.ibuf && e.count == d.count {
            return e;
        }
    }
    if insert == 0 || count >= WIDE_MAX {
        return ptr::null();
    }
    let slot = unsafe { entries.add(count) };
    unsafe {
        slot.write(Wide {
            ibuf: d.ibuf,
            count: d.count,
            gpu: 0,
        })
    };
    *n += 1;
    slot
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_ix_wide(
    entries: *mut Wide,
    n: i32,
    jobs: Arena,
    encoder: *const c_void,
) {
    for (i, e) in unsafe { slice::from_raw_parts_mut(entries, n as usize) }
        .iter_mut()
        .enumerate()
    {
        e.gpu = 0;
        let Some(src) = gpu_address(e.ibuf, e.count as u64) else {
            continue;
        };
        let dst = unsafe { feo_ix_arena(e.count as usize * 2) }.gpu;
        let job = WideJob {
            source: src & !15,
            dst,
            count: e.count as u32,
            shift: (src & 15) as u32,
        };
        let gpu = unsafe { jobs.write(i * size_of::<WideJob>(), job) };
        unsafe { feo_ix_encode(encoder, gpu, 2, (e.count as usize).div_ceil(64), 64) };
        e.gpu = dst;
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Entry {
    ibuf: u64,
    backing: u64,
    count: i32,
    ty: i32,
    prim: i32,
    restart: u64,
    instances: u32,
    base: i32,
    base_instance: u32,
    gpu: u64,
    args: u64,
}

#[repr(C)]
#[derive(PartialEq)]
struct Version {
    epoch: u64,
    sub: u64,
    pool: u64,
    sparse: u64,
}

#[repr(C)]
struct Cache {
    entries: [Entry; TRST_MAX],
    n: i32,
    unknown: i32,
    lo: u64,
    hi: u64,
    writer: u64,
    version: Version,
}

impl Cache {
    fn live(&self) -> bool {
        self.n != 0 && self.version == unsafe { feo_ix_version() }
    }

    fn find(&self, d: &Indexed, marker: u64) -> Option<usize> {
        if d.ibuf == 0 || !self.live() {
            return None;
        }
        self.entries[..self.n as usize].iter().position(|e| {
            e.ibuf == d.ibuf
                && e.count == d.count
                && e.ty == d.ty
                && e.prim == d.prim
                && e.restart == marker
                && e.instances == d.instances.max(1) as u32
                && e.base == d.base
                && e.base_instance == d.base_instance as u32
        })
    }

    fn push(&mut self, d: &Indexed, marker: u64, backing: u64) {
        self.entries[self.n as usize] = Entry {
            ibuf: d.ibuf,
            backing,
            count: d.count,
            ty: d.ty,
            prim: d.prim,
            restart: marker,
            instances: d.instances.max(1) as u32,
            base: d.base,
            base_instance: d.base_instance as u32,
            gpu: 0,
            args: 0,
        };
        self.n += 1;
        if backing == 0 {
            self.unknown = 1;
        } else {
            self.lo = self.lo.min(backing);
            self.hi = self.hi.max(backing.wrapping_add(d.bytes()));
        }
    }
}

impl Indexed {
    fn bytes(&self) -> u64 {
        (self.count as u64).wrapping_shl(self.ty as u32)
    }

    fn active(&self, rst: Restart) -> bool {
        if self.ind != 0 || self.mdi_count != 0 || self.count <= 0 || !(0..=2).contains(&self.ty) {
            return false;
        }
        if self.prim == 8 {
            return self.count >= 4
                && trst_capacity(8, self.count as u32) <= (u32::MAX / 4) as usize;
        }
        self.prim == 4 && rst.on != 0 && (rst.index as u64) < (1u64 << (8 << self.ty))
    }
}

#[unsafe(no_mangle)]
extern "C" fn trst_capacity(prim: i32, count: u32) -> usize {
    if prim == 8 {
        (count as usize / 2).saturating_sub(1) * 6
    } else {
        count as usize
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn trst_active_for(draw: *const Indexed, rst: Restart) -> i32 {
    unsafe { draw.as_ref() }
        .is_some_and(|d| d.active(rst))
        .into()
}

#[unsafe(no_mangle)]
extern "C-unwind" fn feo_ix_find(cache: &Cache, d: &Indexed, marker: u64) -> *const Entry {
    cache
        .find(d, marker)
        .map_or(ptr::null(), |i| &cache.entries[i])
}

// A copy is also ordered after preceding shader writes. A disjoint range
// proves independence only if no shader could have changed the indices.
#[unsafe(no_mangle)]
extern "C-unwind" fn feo_ix_write(cache: &mut Cache, dst: u64, n: u64, advance: i32, writer: u64) {
    let current = unsafe { feo_ix_version() };
    let v = &cache.version;
    if cache.n == 0
        || v.epoch != current.epoch
        || v.sub != current.sub
        || v.sparse != current.sparse
        || (advance != 0 && cache.writer != writer)
    {
        return;
    }
    let lo = unsafe { nvn_sparse_backing_span(dst, n) };
    let hi = lo.wrapping_add(n);
    if lo == 0 || cache.unknown != 0 || (lo < cache.hi && cache.lo < hi) {
        for e in &mut cache.entries[..cache.n as usize] {
            let bytes = (e.count as u64).wrapping_shl(e.ty as u32);
            if lo == 0 || e.backing == 0 || (lo < e.backing.wrapping_add(bytes) && e.backing < hi) {
                e.ibuf = 0;
            }
        }
    }
    if advance != 0 {
        cache.version.epoch = cache.version.epoch.wrapping_add(1);
    }
}

// ABI shared with metal_commands::feo_op_next. The cursor and all nested
// return lists are borrowed for one bounded lookahead only.
#[repr(C)]
struct Command {
    address: *const u8,
    header: Header,
}

#[repr(C)]
struct Header {
    op: u32,
    size: u32,
}

#[repr(C)]
struct Cursor {
    next: *const u8,
    returns: [*const u8; 8],
    depth: i32,
    handle: i32,
    bad: i32,
    pass_multi: i32,
}

#[derive(Default)]
struct Updates {
    ranges: [(u64, u64); 32],
    n: usize,
    last: (u64, u64),
}

impl Updates {
    fn note(&mut self, dst: u64, bytes: u64) -> bool {
        if bytes == 0 || (dst, bytes) == self.last {
            return true;
        }
        let lo = unsafe { nvn_sparse_backing_span(dst, bytes) };
        if lo == 0 {
            return false;
        }
        self.last = (dst, bytes);
        let hi = lo.wrapping_add(bytes);
        // Keep replay order. Only the first touching interval is extended.
        for (a, b) in &mut self.ranges[..self.n] {
            if lo <= *b && *a <= hi {
                *a = lo.min(*a);
                *b = hi.max(*b);
                return true;
            }
        }
        if self.n == self.ranges.len() {
            return false;
        }
        self.ranges[self.n] = (lo, hi);
        self.n += 1;
        true
    }
    fn hits(&self, lo: u64, bytes: u64) -> bool {
        let hi = lo.wrapping_add(bytes);
        self.n != 0 && (lo == 0 || self.ranges[..self.n].iter().any(|&(a, b)| lo < b && a < hi))
    }
}

impl Command {
    // Direct indexed draws are normally truncated just before the indirect
    // address. Replay zero-extends every shorter record in the same way.
    unsafe fn indexed(&self) -> Indexed {
        let mut d = MaybeUninit::<Indexed>::zeroed();
        let bytes = (self.header.size.saturating_sub(8) as usize).min(size_of::<Indexed>());
        unsafe {
            ptr::copy_nonoverlapping(self.address.add(8), d.as_mut_ptr().cast(), bytes);
            d.assume_init()
        }
    }
}

// A CPU-view query may enter the driver. Borrow the cache only between
// calls, so that nested write notifications can invalidate entries.
unsafe fn upcoming(
    cache: *mut Cache,
    mut rst: Restart,
    cursor: &mut Cursor,
    handles: *const u64,
    count: i32,
    full: u32,
) {
    let mut updates = Updates::default();
    for _ in 0..200_000 {
        if unsafe { (*cache).n } as usize >= TRST_MAX {
            break;
        }
        let command = unsafe { feo_op_next(cursor, handles, count) };
        if command.address.is_null() {
            break;
        }
        let payload = unsafe { command.address.add(8) };
        match command.header.op {
            // Buffer copies, dispatch, clears, acceleration structures and ray tracing.
            6 | 27 | 34 | 39 | 60 | 61 | 63 => break,
            7 => {
                if command.header.size < 24 {
                    break;
                }
                let [dst, bytes] = unsafe { payload.cast::<[u64; 2]>().read_unaligned() };
                if !updates.note(dst, bytes) {
                    break;
                }
            }
            28 if command.header.size >= 12
                && unsafe { payload.cast::<u32>().read_unaligned() } & full != 0 =>
            {
                break;
            }
            48 if command.header.size >= 16 => {
                rst = unsafe { payload.cast::<Restart>().read_unaligned() }
            }
            26 => {
                let d = unsafe { command.indexed() };
                if !d.active(rst)
                    || unsafe { (*cache).find(&d, rst.marker()) }.is_some()
                    || unsafe { feo_ix_cpu(&d) } != 0
                {
                    continue;
                }
                let lo = unsafe { nvn_sparse_backing_span(d.ibuf, d.bytes()) };
                if !updates.hits(lo, d.bytes()) {
                    unsafe { (*cache).push(&d, rst.marker(), lo) };
                }
            }
            _ => {}
        }
    }
}

// A negative result denotes a cache hit (-1 - entry index). Otherwise
// return the start of the newly appended range for the compute pass.
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_ix_scan(
    state: *mut Cache,
    draw: *const Indexed,
    rst: Restart,
    next: *const u8,
    returns: *const *const u8,
    depth: i32,
    handles: *const u64,
    count: i32,
    full: u32,
) -> i32 {
    let version = unsafe { feo_ix_version() };
    let cache = unsafe { &mut *state };
    if cache.n == 0 || cache.version != version || cache.n as usize > TRST_MAX - 8 {
        cache.n = 0;
        cache.version = version;
        cache.writer = u64::MAX;
        cache.lo = u64::MAX;
        cache.hi = 0;
        cache.unknown = 0;
    }
    let start = cache.n;
    if let Some(d) = unsafe { draw.as_ref() } {
        if let Some(i) = cache.find(d, rst.marker()) {
            return -1 - i as i32;
        }
        let backing = unsafe { nvn_sparse_backing_span(d.ibuf, d.bytes()) };
        cache.push(d, rst.marker(), backing);
    }
    if !next.is_null() && (0..=8).contains(&depth) {
        let mut cursor = Cursor {
            next,
            returns: [ptr::null(); 8],
            depth,
            handle: 0,
            bad: 0,
            pass_multi: 1,
        };
        if depth != 0 {
            unsafe {
                ptr::copy_nonoverlapping(returns, cursor.returns.as_mut_ptr(), depth as usize)
            };
        }
        unsafe { upcoming(state, rst, &mut cursor, handles, count, full) };
    }
    start
}

#[repr(C)]
struct RestartJob {
    source: u64,
    dst: u64,
    args: u64,
    count: u32,
    shift: u32,
    width: u32,
    restart: u32,
    instances: u32,
    base: i32,
    base_instance: u32,
    flags: u32,
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_ix_restart_jobs(
    entries: *mut Entry,
    n: i32,
    job_gpu: *mut u64,
) -> i32 {
    // Resolve before reserving the table. Jobs must be dense even when a
    // buffer cannot be mapped. Keep at most one local record per draw.
    // Avoid clearing the entire 4 KiB array on a single-draw dispatch.
    let mut valid = [MaybeUninit::<(usize, u64)>::uninit(); TRST_MAX];
    let mut jobs = 0;
    for i in 0..n as usize {
        let e = unsafe { &mut *entries.add(i) };
        e.gpu = 0;
        e.args = 0;
        if e.count <= 0
            || !(0..=2).contains(&e.ty)
            || trst_capacity(e.prim, e.count as u32) > (u32::MAX / 4) as usize
        {
            continue;
        }
        let (ibuf, bytes) = (e.ibuf, (e.count as u64) << e.ty);
        let mut gpu = 0;
        if unsafe { feo_ix_gpu(ibuf, bytes, &mut gpu) } != 0 {
            valid[jobs].write((i, gpu));
            jobs += 1;
        }
    }
    if jobs == 0 {
        return 0;
    }
    let table = unsafe { feo_ix_arena(jobs * size_of::<RestartJob>()) };
    for (k, slot) in valid[..jobs].iter().enumerate() {
        // The first pass increments jobs only after initializing this slot.
        let (i, src) = unsafe { slot.assume_init() };
        let entry = unsafe { entries.add(i) };
        let e = unsafe { *entry };
        let bytes = (trst_capacity(e.prim, e.count as u32) * 4 + 15) & !15;
        let dst = unsafe { feo_ix_arena(bytes + 32) }.gpu;
        let args = dst.wrapping_add(bytes as u64);
        let job = RestartJob {
            source: src & !15,
            dst,
            args,
            count: e.count as u32,
            shift: (src & 15) as u32,
            width: 1 << e.ty,
            restart: e.restart as u32,
            instances: e.instances,
            base: e.base,
            base_instance: e.base_instance,
            flags: u32::from(e.prim == 8) | (u32::from(e.restart == NO_RESTART) << 1),
        };
        unsafe {
            table.write(k * size_of::<RestartJob>(), job);
            (*entry).gpu = dst;
            (*entry).args = args;
        }
    }
    unsafe { job_gpu.write(table.gpu) };
    jobs as i32
}

// The caller has waited for writes and checked the 20-byte indirect record
// for CPU readability. Resolve only the bounded chunk consumed by this draw.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_ix_resolve(
    d: *const Indexed,
    out: *mut Indexed,
    words: *mut [u32; 5],
) -> i32 {
    let (record, ty, ibuf) = unsafe { ((*d).ind, (*d).ty, (*d).ibuf) };
    let args = unsafe { (record as *const [u32; 5]).read_unaligned() };
    unsafe { words.write(args) };
    let [n, instances, first, base, base_instance] = args;
    if n == 0 || instances == 0 {
        return 0;
    }
    if n > i32::MAX as u32 || instances > i32::MAX as u32 || !(0..=2).contains(&ty) {
        return -1;
    }
    let Some(start) = ibuf.checked_add((first as u64) << ty) else {
        return -1;
    };
    let bytes = (n as u64) << ty;
    if start.checked_add(bytes).is_none() || unsafe { mtl_addr_known(start, bytes) } == 0 {
        return -1;
    }
    unsafe {
        ptr::copy(d, out, 1);
        (*out).count = n as i32;
        (*out).instances = instances as i32;
        (*out).ibuf = start;
        (*out).base = base as i32;
        (*out).base_instance = base_instance as i32;
        (*out).ind = 0;
        (*out).mdi_count = 0;
        (*out).mdi_index = 0;
    }
    1
}

#[repr(C)]
struct Memo {
    addr: u64,
    sparse: u64,
    pool: u64,
    value: i32,
}

#[unsafe(no_mangle)]
extern "C-unwind" fn feo_ix_sparse(
    memo: &mut [Memo; 8],
    next: &mut u32,
    addr: u64,
    sparse: u64,
    pool: u64,
) -> i32 {
    for m in memo.iter() {
        if (m.addr, m.sparse, m.pool) == (addr, sparse, pool) {
            return m.value;
        }
    }
    let span = unsafe { nvn_vpool_mapped_span(addr) };
    let mut len = 0;
    let value =
        i32::from(span != 0 && (unsafe { feo_ix_contiguous(addr, &mut len) } == 0 || len < span));
    memo[(*next & 7) as usize] = Memo {
        addr,
        sparse,
        pool,
        value,
    };
    *next = next.wrapping_add(1);
    value
}

// Coalesce adjacent pages into a lookup. A failed lookup can straddle a
// mapping boundary, so retry the first page and then the remaining suffix.
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_ix_pages(out: *mut u64, source: *const *const u8, count: u32) {
    let pages = unsafe { slice::from_raw_parts(source, count as usize) };
    let mut i = 0;
    while i < pages.len() {
        if pages[i].is_null() {
            unsafe { out.add(i).write(0) };
            i += 1;
            continue;
        }
        let mut end = i + 1;
        while end < pages.len() && pages[end] == pages[end - 1].wrapping_add(4096) {
            end += 1;
        }
        // Keep the end of the run across retries. Re-scanning a long
        // contiguous suffix for every failed lookup costs quadratic time.
        while i < end {
            if let Some(gpu) = gpu_address(pages[i] as u64, ((end - i) as u64) << 12) {
                for j in i..end {
                    unsafe { out.add(j).write(gpu.wrapping_add(((j - i) as u64) << 12)) };
                }
                i = end;
            } else {
                let gpu = gpu_address(pages[i] as u64, 4096).unwrap_or(0);
                unsafe { out.add(i).write(gpu) };
                i += 1;
            }
        }
    }
}

const _: () = {
    assert!(size_of::<Draw>() == 48 && size_of::<Indexed>() == 56 && size_of::<Restart>() == 8);
    assert!(size_of::<Arena>() == 24 && size_of::<Command>() == 16 && size_of::<Cursor>() == 88);
    assert!(size_of::<Indirect>() == 48 && size_of::<Wide>() == 24);
    assert!(size_of::<Entry>() == 72 && size_of::<Cache>() == 18496 && size_of::<Memo>() == 32);
    // The four compute records are read verbatim by the MSL kernels.
    assert!(size_of::<ArrayJob>() == 24 && size_of::<ElementJob>() == 48);
    assert!(size_of::<WideJob>() == 24 && size_of::<RestartJob>() == 56);
};
