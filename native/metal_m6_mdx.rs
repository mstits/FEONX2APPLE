// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Indirect draw masking and sparse index compaction. The serialized replay
//! thread owns the tag tables. Keep only indices across calls that may flush
//! a pass, retire the tag, or re-enter replay. All GPU writes are made in
//! submission-owned arena slices, never to command memory.
#[path = "metal_m6_ring.rs"]
mod ring;

use super::{
    Draw, Mesh, Range, SLOTS, feo_mdx_c0_slot, feo_mdx_slot_ib, feo_mdxr_find, mdx_multi_span,
    mdx_site,
};
use core::{cell::Cell, ffi::c_void, ptr};

const QMAX: usize = SLOTS / 4;
const RMAX: usize = 128;
const MESH_1D: i32 = 0x40;
const MESH_3D: i32 = 0x41;
const GRID: u32 = 1024;
const C0_MESH_DIM: u64 = 0x8e0;

#[repr(C)]
#[derive(Default)]
struct Arrays {
    prim: i32,
    first: i32,
    count: i32,
    instances: i32,
    base_instance: i32,
    ind: u64,
    cnt: u64,
    index: i32,
}

#[repr(C)]
#[derive(Default)]
struct Indexed {
    prim: i32,
    ty: i32,
    count: i32,
    base: i32,
    base_instance: i32,
    instances: i32,
    ibuf: u64,
    ind: u64,
    cnt: u64,
    index: i32,
}

#[repr(C)]
#[derive(Default)]
struct Multi {
    ind: u64,
    cnt: u64,
    ibuf: u64,
    stride: i64,
    max: i32,
    prim: i32,
    ty: i32,
}

#[repr(C)]
#[derive(Default)]
struct Binding {
    program: *const c_void,
    stages: i32,
}

#[repr(C)]
#[derive(Default)]
struct Cursor {
    next: *const u8,
    returns: [*const u8; 8],
    depth: i32,
    rest: i32,
    bad: i32,
    multi: i32,
}

#[repr(C)]
struct Header {
    op: u32,
    size: u32,
}

#[repr(C)]
struct Command {
    address: *const u8,
    header: Header,
}

impl Command {
    // Recording can omit the indirect tail. The replay cursor guarantees
    // the reported byte count is readable even for shortened draws.
    fn payload<T: Default>(&self) -> T {
        let mut record = T::default();
        let size = (self.header.size.saturating_sub(8) as usize).min(size_of::<T>());
        unsafe {
            ptr::copy_nonoverlapping(self.address.add(8), ptr::from_mut(&mut record).cast(), size)
        };
        record
    }
}

#[repr(C)]
struct Replay {
    current: *const u8,
    next: *const u8,
    returns: *const *const u8,
    handles: *const u64,
    depth: i32,
    nhandles: i32,
    active: *const Multi,
    programs: [*const c_void; 5],
}

#[repr(C)]
struct Tables {
    draws: *mut [Draw; SLOTS],
    meshes: *mut [Mesh; SLOTS],
    ranges: *mut [Range; RMAX],
    ndraws: *mut i32,
    nmeshes: *mut i32,
    nranges: *mut i32,
    tag: *mut u64,
    stop: *mut *const u8,
}

const _: () = {
    assert!(size_of::<Replay>() == 88);
    assert!(size_of::<Tables>() == 64);
    assert!(size_of::<Arrays>() == 48 && size_of::<Indexed>() == 56 && size_of::<Multi>() == 48);
    assert!(size_of::<Cursor>() == 88 && size_of::<Command>() == 16);
};

unsafe extern "C" {
    fn feo_op_next(cursor: *mut Cursor, handles: *const u64, count: i32) -> Command;
    fn nvn_sparse_backing_span(addr: u64, len: u64) -> u64;
}

unsafe extern "C-unwind" {
    fn feo_m6_ib_sparse(ibuf: u64) -> i32;
    fn feo_m6_icb_ok(m: &Multi, words: u32) -> i32;
    fn feo_m6_want(a: *const Arrays, i: *const Indexed) -> i32;
    fn feo_m6_want_multi(m: &Multi) -> i32;
    fn feo_m6_extra(programs: *const *const c_void, a: *const Arrays, i: *const Indexed) -> u32;
    fn feo_m6_stages(program: *const c_void) -> u8;
    fn feo_m6_hw() -> i32;
    fn feo_m6_hoisted(p: *const u8) -> i32;
    fn feo_m6_split();
    fn feo_m6_haz_active() -> i32;
    fn feo_m6_haz(lo: u64, hi: u64);
    fn feo_m6_flush(had_prior: i32) -> i32;
    fn feo_m6_backing(addr: u64, lo: u64, len: u64);
    fn feo_m6_sorted();
}

#[derive(Default, Clone, Copy)]
struct Span {
    lo: u64,
    hi: u64,
}

impl Span {
    fn backing(addr: u64, len: u64) -> Self {
        let lo = unsafe { nvn_sparse_backing_span(addr, len) };
        if let Some(hi) = lo.checked_add(len) {
            return Self { lo, hi };
        }
        Self::default()
    }

    fn overlaps(self, other: Self) -> bool {
        self.lo < other.hi && other.lo < self.hi
    }

    fn include(&mut self, other: Self) {
        self.lo = self.lo.min(other.lo);
        self.hi = self.hi.max(other.hi);
    }
}

#[derive(Default)]
struct Writes(Vec<(Span, *const u8)>);

impl Writes {
    fn add(&mut self, span: Span, p: *const u8) -> bool {
        for (prior, site) in &mut self.0 {
            if prior.lo == span.lo && prior.hi == span.hi {
                *site = p;
                return true;
            }
        }
        if self.0.len() == 64 {
            return false;
        }
        self.0.push((span, p));
        true
    }

    fn first(&self, addr: u64, len: u64) -> Option<*const u8> {
        if self.0.is_empty() {
            return None;
        }
        let span = Span::backing(addr, len);
        self.0
            .iter()
            .find(|(s, _)| span.lo == 0 || s.overlaps(span))
            .map(|(_, p)| *p)
    }
}

#[derive(Default, Clone, Copy)]
struct Key {
    ind: u64,
    cnt: u64,
    ibuf: u64,
    index: u32,
    words: u32,
    ty: u8,
    sparse: bool,
}

impl Key {
    fn width(self) -> u64 {
        4 * match self.words & 7 {
            0 => 2,
            n => n as u64,
        }
    }

    fn counted(self) -> bool {
        self.words & 7 >= 4 && self.words & 8 == 0
    }

    fn spans(self) -> [Span; 2] {
        [
            Span::backing(self.ind, self.width()),
            if self.counted() {
                Span::backing(self.cnt, 4)
            } else {
                Span::default()
            },
        ]
    }
}

struct Work {
    key: Key,
    site: u64,
    draw: Option<usize>,
    mesh: Option<usize>,
    spans: [Span; 2],
}

struct Batch {
    key: Key,
    stride: i64,
    max: u32,
    prim: u8,
    icb: bool,
    lo: u64,
    size: u64,
    slot: usize,
    spans: [Span; 2],
}

impl Tables {
    fn prior(&self) -> bool {
        unsafe { *self.ndraws != 0 || *self.nmeshes != 0 || *self.nranges != 0 }
    }

    fn draw(&self, k: Key) -> Option<usize> {
        let index = if k.counted() { k.index } else { 0 };
        unsafe {
            let tag = *self.tag;
            let i = feo_mdx_slot_ib(
                &*self.draws,
                tag,
                k.ind,
                k.cnt,
                k.words,
                index,
                k.ibuf,
                k.ty,
            );
            let e = &mut (*self.draws)[i];
            if e.tag == tag {
                return None;
            }
            *e = Draw {
                ind: k.ind,
                cnt: k.cnt,
                out: 0,
                tag,
                ibuf: k.ibuf,
                ib_gpu: 0,
                ib_len: 0,
                words: k.words,
                index,
                itype: k.ty,
            };
            *self.ndraws += 1;
            Some(i)
        }
    }

    fn mesh(&self, ind: u64, site: u64) -> Option<usize> {
        if ind == 0 {
            return None;
        }
        unsafe {
            let tag = *self.tag;
            let i = feo_mdx_c0_slot(&*self.meshes, tag, ind, site);
            let e = &mut (*self.meshes)[i];
            if e.tag == tag {
                return None;
            }
            *e = Mesh {
                ind,
                site,
                gpu: 0,
                tag,
                buf: ptr::null_mut(),
                cpu: ptr::null_mut(),
            };
            *self.nmeshes += 1;
            Some(i)
        }
    }

    fn insert(&self, batch: &mut Batch) {
        let k = batch.key;
        unsafe {
            batch.slot = *self.nranges as usize;
            (*self.ranges)[batch.slot] = Range {
                ind: k.ind,
                cnt: k.cnt,
                out: 0,
                tag: *self.tag,
                ibuf: k.ibuf,
                ib_gpu: 0,
                ib_len: 0,
                icb_range_gpu: 0,
                icb: ptr::null_mut(),
                stride: batch.stride,
                max_n: batch.max,
                words: k.words,
                itype: k.ty,
                prim: batch.prim,
                use_icb: batch.icb.into(),
            };
            *self.nranges += 1;
        }
    }
}

// Keep only POD scratch storage between scans. Taking it out of the thread
// local also leaves nested replay with an independent, initially empty queue.
#[derive(Default)]
struct Scratch {
    jobs: Vec<Work>,
    batches: Vec<Batch>,
    writes: Writes,
}

thread_local! {
    static SCRATCH: Cell<Scratch> = Cell::default();
}

struct Scan<'a> {
    table: &'a Tables,
    scratch: Scratch,
    hull: Span,
    programs: [*const c_void; 5],
    track: bool,
}

fn sparse(ty: i32, ibuf: u64) -> bool {
    ty >= 1 && unsafe { feo_m6_ib_sparse(ibuf) != 0 }
}

fn range(m: &Multi, width: u64) -> Option<(u64, u64)> {
    let (mut lo, mut size) = (0, 0);
    (unsafe { mdx_multi_span(m.ind, m.stride, m.max as u32, width, &mut lo, &mut size) } != 0)
        .then_some((lo, size))
}

impl Scan<'_> {
    fn take(&mut self, key: Key, site: u64) {
        if self.scratch.jobs.len() >= QMAX {
            return;
        }
        let draw = self.table.draw(key);
        let mesh = if key.words == 3 {
            self.table.mesh(key.ind, site)
        } else {
            None
        };
        if draw.is_none() && mesh.is_none() {
            return;
        }
        let spans = key.spans();
        self.hull.include(spans[0]);
        if key.counted() {
            self.hull.include(spans[1]);
        }
        self.scratch.jobs.push(Work {
            key,
            site,
            draw,
            mesh,
            spans,
        });
    }

    fn batch(&mut self, m: &Multi, words: u32, allow: bool, lo: u64, size: u64) {
        let sp = sparse(m.ty, m.ibuf);
        let icb = allow && unsafe { feo_m6_icb_ok(m, words) != 0 };
        let use_ib = sp || (icb && m.ty >= 1);
        let key = Key {
            ind: m.ind,
            cnt: m.cnt,
            words,
            ibuf: if use_ib { m.ibuf } else { 0 },
            ty: if use_ib { m.ty as u8 } else { 0 },
            sparse: sp,
            ..Key::default()
        };
        let prim = if icb { m.prim as u8 } else { 0 };
        let t = self.table;
        let n = unsafe { *t.nranges };
        if n >= RMAX as i32
            || !unsafe {
                feo_mdxr_find(
                    t.ranges.cast(),
                    n,
                    *t.tag,
                    key.ind,
                    key.cnt,
                    m.stride,
                    m.max as u32,
                    words,
                    key.ibuf,
                    key.ty,
                    prim,
                    icb.into(),
                )
            }
            .is_null()
        {
            return;
        }
        let spans = [Span::backing(lo, size), Span::backing(m.cnt, 4)];
        self.hull.include(spans[0]);
        self.hull.include(spans[1]);
        let mut batch = Batch {
            key,
            stride: m.stride,
            max: m.max as u32,
            prim,
            icb,
            lo,
            size,
            slot: 0,
            spans,
        };
        t.insert(&mut batch);
        self.scratch.batches.push(batch);
    }

    fn update(&mut self, cmd: &Command) -> bool {
        if cmd.header.size < 24 {
            return false;
        }
        let [dst, len] = cmd.payload::<[u64; 2]>();
        if len == 0 {
            return true;
        }
        let span = Span::backing(dst, len);
        if span.lo == 0 || self.hull.lo == 0 {
            return false;
        }
        if span.overlaps(self.hull) {
            let hit = |s: &[Span; 2]| s[0].overlaps(span) || s[1].overlaps(span);
            if self.scratch.jobs.iter().any(|job| hit(&job.spans))
                || self.scratch.batches.iter().any(|b| hit(&b.spans))
            {
                return false;
            }
        }
        self.scratch.writes.add(span, cmd.address)
    }

    fn extra(&self, arrays: *const Arrays, indexed: *const Indexed) -> u32 {
        if self.track {
            unsafe { feo_m6_extra(self.programs.as_ptr(), arrays, indexed) }
        } else {
            0
        }
    }

    fn bind(&mut self, b: Binding) {
        let mut bits = b.stages & 31 | (b.stages & 0xc0) >> 3;
        if bits & 1 != 0 && !b.program.is_null() {
            let mask = unsafe { feo_m6_stages(b.program) };
            if mask & 0x1e != 0 && mask & 0xc1 == 0 {
                bits &= !1;
            }
        }
        for (stage, program) in self.programs.iter_mut().enumerate() {
            if bits >> stage & 1 != 0 {
                *program = b.program;
            }
        }
    }

    fn visit_batch(&mut self, m: &Multi) -> Option<*const u8> {
        if unsafe { feo_m6_want_multi(m) } == 0 {
            return None;
        }
        let (width, extra) = if m.ty < 0 {
            let a = Arrays {
                prim: m.prim,
                instances: 1,
                ind: m.ind,
                cnt: m.cnt,
                ..Default::default()
            };
            (4, self.extra(&a, ptr::null()))
        } else {
            let i = Indexed {
                prim: m.prim,
                ty: m.ty,
                instances: 1,
                ind: m.ind,
                cnt: m.cnt,
                ibuf: m.ibuf,
                ..Default::default()
            };
            (5, self.extra(ptr::null(), &i))
        };
        let (lo, size) = range(m, width as u64 * 4)?;
        let writes = &self.scratch.writes;
        if let Some(stop) = writes.first(lo, size).or_else(|| writes.first(m.cnt, 4)) {
            return Some(stop);
        }
        self.batch(m, width | extra, extra == 0, lo, size);
        None
    }

    fn visit_draw(
        &mut self,
        a: Option<&Arrays>,
        i: Option<&Indexed>,
        lead: Option<u32>,
        p: *const u8,
        returns: *const *const u8,
        depth: i32,
    ) -> Option<*const u8> {
        let mut site = 0;
        let mut k = Key::default();
        if let Some(a) = a {
            if lead.is_none() && a.ind == 0 {
                return None;
            }
            k.ind = a.ind;
            k.index = GRID;
            match a.prim {
                MESH_1D => k.cnt = a.ind,
                MESH_3D => {
                    k.cnt = a.ind.wrapping_add(1);
                    k.words = 3;
                    if !p.is_null() {
                        site = unsafe { mdx_site(p, returns, depth) };
                    }
                }
                _ => {
                    let extra = lead.unwrap_or_else(|| self.extra(a, ptr::null()));
                    if lead.is_none() && extra == 0 && unsafe { feo_m6_want(a, ptr::null()) } == 0 {
                        return None;
                    }
                    k.index = a.index as u32;
                    k.cnt = if a.cnt == 0 { a.ind } else { a.cnt };
                    k.words = 4 | extra;
                }
            }
        } else {
            let i = i?;
            if lead.is_none() && i.ind == 0 {
                return None;
            }
            let extra = lead.unwrap_or_else(|| self.extra(ptr::null(), i));
            if lead.is_none() && extra == 0 && unsafe { feo_m6_want(ptr::null(), i) } == 0 {
                return None;
            }
            k.ind = i.ind;
            k.cnt = if i.cnt == 0 { i.ind } else { i.cnt };
            k.index = i.index as u32;
            k.words = 5
                | extra
                | if i.cnt == 0 && (lead.is_some() || extra == 0) {
                    8
                } else {
                    0
                };
            if sparse(i.ty, i.ibuf) {
                k.sparse = true;
                k.ibuf = i.ibuf;
                k.ty = i.ty as u8;
            }
        }
        if lead.is_none() {
            let writes = &self.scratch.writes;
            if let Some(stop) = writes.first(k.ind, k.width()).or_else(|| {
                if k.counted() {
                    writes.first(k.cnt, 4)
                } else {
                    None
                }
            }) {
                return Some(stop);
            }
        }
        self.take(k, site);
        None
    }

    fn scan(&mut self, replay: &Replay) {
        if replay.next.is_null() || !(0..=8).contains(&replay.depth) {
            return;
        }
        self.track = unsafe { feo_m6_hw() == 0 };
        let mut cursor = Cursor {
            next: replay.next,
            depth: replay.depth,
            multi: 1,
            ..Default::default()
        };
        if replay.depth > 0 {
            unsafe {
                ptr::copy_nonoverlapping(
                    replay.returns,
                    cursor.returns.as_mut_ptr(),
                    replay.depth as usize,
                )
            };
        }
        for _ in 0..200_000 {
            if self.scratch.jobs.len() == QMAX || self.scratch.batches.len() == RMAX {
                break;
            }
            let cmd = unsafe { feo_op_next(&mut cursor, replay.handles, replay.nhandles) };
            // The adapter checks these opcodes and the replay cursor ABI.
            // A dispatch already hoisted out of this pass cannot affect it.
            let stop = match cmd.header.op {
                0 | 6 | 34 | 39 | 44 | 60 | 61 | 63 => break,
                27 if unsafe { feo_m6_hoisted(cmd.address) } == 0 => break,
                45 if self.track => break,
                14 if self.track => {
                    self.bind(cmd.payload());
                    continue;
                }
                7 if !self.update(&cmd) => Some(cmd.address),
                55 => self.visit_batch(&cmd.payload()),
                25 | 26 => {
                    let array = (cmd.header.op == 25).then(|| cmd.payload());
                    let indexed = (cmd.header.op == 26).then(|| cmd.payload());
                    self.visit_draw(
                        array.as_ref(),
                        indexed.as_ref(),
                        None,
                        cmd.address,
                        cursor.returns.as_ptr(),
                        cursor.depth,
                    )
                }
                _ => None,
            };
            if let Some(p) = stop {
                unsafe { *self.table.stop = p };
                break;
            }
        }
    }

    fn expand(&mut self, m: &Multi, a: Option<&Arrays>, i: Option<&Indexed>, extra: u32) {
        let (start, words) = match (a, i) {
            (Some(a), _) => (a.index, 4),
            (_, Some(i)) => (i.index, 5),
            _ => return,
        };
        let mut key = Key {
            words: words | extra,
            cnt: m.cnt,
            ..Default::default()
        };
        if let Some(i) = i
            && sparse(i.ty, i.ibuf)
        {
            key.sparse = true;
            key.ty = i.ty as u8;
            key.ibuf = i.ibuf;
        }
        for index in start.saturating_add(1)..m.max {
            if self.scratch.jobs.len() == QMAX {
                break;
            }
            key.ind = m
                .ind
                .wrapping_add((index as u64).wrapping_mul(m.stride as u64));
            key.index = index as u32;
            self.take(key, 0);
        }
    }

    fn hazards(&self) {
        if unsafe { feo_m6_haz_active() } == 0 {
            return;
        }
        let check = |addr: u64, size: u64| {
            if let Some(end) = addr.checked_add(size) {
                unsafe { feo_m6_haz(addr, end) };
            }
        };
        for job in &self.scratch.jobs {
            if unsafe { feo_m6_haz_active() } == 0 {
                break;
            }
            check(job.key.ind, job.key.width());
            if job.key.counted() {
                check(job.key.cnt, 4);
            }
        }
        for b in &self.scratch.batches {
            if unsafe { feo_m6_haz_active() } == 0 {
                break;
            }
            check(b.lo, b.size);
            check(b.key.cnt, 4);
        }
    }

    fn flush(&mut self, prior: bool) {
        unsafe { feo_m6_split() };
        self.hazards();
        // Ending the pass and draining deferred writes can invalidate all
        // previously masked records. The jobs here have not run yet. Rebuild
        // those entries only, using the mapping visible after the drain.
        let flags = unsafe { feo_m6_flush(prior.into()) };
        if flags & 1 != 0 {
            for job in &mut self.scratch.jobs {
                job.draw = self.table.draw(job.key);
                if job.mesh.is_some() {
                    job.mesh = self.table.mesh(job.key.ind, job.site);
                }
            }
            for batch in &mut self.scratch.batches {
                self.table.insert(batch);
            }
        }
        let remember = |addr: u64, size: u64, span: Span| {
            let lo = if flags & 2 != 0 {
                Span::backing(addr, size).lo
            } else {
                span.lo
            };
            unsafe { feo_m6_backing(addr, lo, size) };
        };
        for job in &self.scratch.jobs {
            remember(job.key.ind, job.key.width(), job.spans[0]);
            if job.key.counted() {
                remember(job.key.cnt, 4, job.spans[1]);
            }
        }
        for batch in &self.scratch.batches {
            remember(batch.lo, batch.size, batch.spans[0]);
            remember(batch.key.cnt, 4, batch.spans[1]);
        }
        unsafe { feo_m6_sorted() };
    }
}

#[repr(C)]
struct Arena {
    off: usize,
    cpu: *mut u8,
    gpu: u64,
}

impl Arena {
    fn new(size: usize) -> Self {
        unsafe { feo_ix_arena(size) }
    }

    // Every allocation reserves the complete header array and the output
    // slices before writing the first header. A subsequent arena allocation
    // can change the current buffer but keeps all earlier storage resident.
    fn store<T>(&self, offset: usize, value: T) {
        unsafe { self.cpu.add(offset).cast::<T>().write_unaligned(value) };
    }
}

#[repr(C)]
#[derive(Default)]
struct Staging {
    indices: u64,
    len: u64,
    cursor: u64,
    jobs: u64,
    capacity: u32,
}

#[repr(C)]
#[derive(Default)]
struct Indirect {
    buffer: *mut c_void,
    resource: u64,
    cursor: u64,
    capacity: u32,
}

#[derive(Default)]
struct Pages {
    gpu: u64,
    offset: u32,
    count: u32,
}

#[repr(C)]
struct MaskJob {
    record: u64,
    count: u64,
    output: u64,
    index: u32,
    words: u32,
}

#[repr(C)]
struct RangeJob {
    record: u64,
    count: u64,
    output: u64,
    stride: i64,
    max: u32,
    words: u32,
}

#[repr(C)]
struct SparseJob {
    record: u64,
    count: u64,
    output: u64,
    pages: u64,
    cursor: u64,
    dispatch: u64,
    jobs: u64,
    index: u32,
    words: u32,
    width: u32,
    offset: u32,
    count_pages: u32,
    pad: u32,
}

#[repr(C)]
struct SparseRange {
    record: u64,
    count: u64,
    output: u64,
    pages: u64,
    cursor: u64,
    dispatch: u64,
    jobs: u64,
    stride: i64,
    max: u32,
    words: u32,
    width: u32,
    offset: u32,
    count_pages: u32,
    pad: u32,
}

#[repr(C)]
struct IcbJob {
    resource: u64,
    record: u64,
    count: u64,
    indices: u64,
    len: u64,
    pages: u64,
    cursor: u64,
    dispatch: u64,
    jobs: u64,
    range: u64,
    indirect: u64,
    icursor: u64,
    stride: i64,
    max: u32,
    prim: u32,
    ty: u32,
    flags: u32,
    page_offset: u32,
    page_count: u32,
}

const _: () = {
    // mdx.metal reads these directly, with a 48-byte stride between results.
    assert!(size_of::<MaskJob>() == 32 && size_of::<RangeJob>() == 40);
    assert!(size_of::<SparseJob>() == 80 && size_of::<SparseRange>() == 88);
    assert!(size_of::<IcbJob>() == 128 && core::mem::offset_of!(IcbJob, stride) == 96);
    assert!(size_of::<Arena>() == 24 && size_of::<Staging>() == 40 && size_of::<Indirect>() == 32);
};

unsafe extern "C-unwind" {
    fn feo_ix_arena(size: usize) -> Arena;
    fn feo_m6_mesh_arena(slot: *mut Mesh);
    fn feo_m6_pages(ibuf: u64, gpu: &mut u64, offset: &mut u32, count: &mut u32) -> i32;
    fn feo_m6_indices(ibuf: u64, gpu: &mut u64, len: &mut u64) -> i32;
    fn feo_m6_dispatch(encoder: *mut c_void, pipeline: u32, gpu: u64, groups: u64, barrier: u32);
    fn feo_m6_done(encoder: *mut c_void, total: u64, icb: u32, cap: u32, sparse: u64);
    fn mtl_gpu_addr(
        addr: u64,
        len: u64,
        buf: *mut *mut c_void,
        off: *mut u64,
        gpu: *mut u64,
    ) -> i32;
}

fn address(addr: u64, len: u64) -> Option<u64> {
    let (mut buf, mut off, mut gpu) = (ptr::null_mut(), 0, 0);
    (unsafe { mtl_gpu_addr(addr, len, &mut buf, &mut off, &mut gpu) } != 0).then_some(gpu)
}

fn pages(ibuf: u64) -> Option<Pages> {
    let mut p = Pages::default();
    (unsafe { feo_m6_pages(ibuf, &mut p.gpu, &mut p.offset, &mut p.count) } != 0).then_some(p)
}

impl Batch {
    fn addresses(&self) -> Option<(u64, u64)> {
        let start = address(self.lo, self.size)?;
        let count = address(self.key.cnt, 4)?;
        Some((start.wrapping_add(self.key.ind - self.lo), count))
    }
}

#[repr(u32)]
#[derive(Clone, Copy)]
enum Kernel {
    Mask,
    Range,
    Sparse,
    SparseRange,
    Copy,
    Plan,
    Encode,
}

struct Encoder<'a> {
    table: &'a Tables,
    metal: *mut c_void,
    staging: Staging,
    dispatch: u64,
    sparse: bool,
    total: u64,
}

impl Encoder<'_> {
    fn launch(&mut self, kernel: Kernel, args: u64, groups: u64, uses_sparse: bool, barrier: bool) {
        let flags = if barrier {
            1
        } else if uses_sparse && !self.sparse {
            2
        } else {
            0
        };
        unsafe { feo_m6_dispatch(self.metal, kernel as u32, args, groups, flags) };
        self.sparse |= uses_sparse;
    }

    fn mask(&mut self, jobs: &[Work], count: usize, sparse: bool) {
        if count == 0 {
            return;
        }
        let stride = if sparse {
            size_of::<SparseJob>()
        } else {
            size_of::<MaskJob>()
        };
        let groups = count.div_ceil(64);
        let header = groups * 64 * stride;
        let arena = Arena::new(header + count * 48);
        // A failed GPU mapping leaves the corresponding job at zero. Pad
        // the final group so no per-lane count check is needed in the kernel.
        unsafe { arena.cpu.write_bytes(0, header) };
        let mut any = false;
        for (j, job) in jobs.iter().filter(|j| j.key.sparse == sparse).enumerate() {
            let key = job.key;
            let Some(record) = address(key.ind, key.width()) else {
                continue;
            };
            let mut count = 0;
            if key.counted() {
                let Some(gpu) = address(key.cnt, 4) else {
                    continue;
                };
                count = gpu;
            }
            let mut output = arena.gpu.wrapping_add((header + 48 * j) as u64);
            if sparse {
                let Some(p) = pages(key.ibuf) else { continue };
                let s = &self.staging;
                if let Some(slot) = job.draw {
                    let draw = unsafe { &mut (*self.table.draws)[slot] };
                    draw.out = output;
                    draw.ib_gpu = s.indices;
                    draw.ib_len = s.len;
                }
                arena.store(
                    j * stride,
                    SparseJob {
                        record,
                        count,
                        output,
                        pages: p.gpu,
                        cursor: s.cursor,
                        dispatch: self.dispatch,
                        jobs: s.jobs,
                        index: key.index,
                        words: key.words,
                        width: if key.ty == 1 { 2 } else { 4 },
                        offset: p.offset,
                        count_pages: p.count,
                        pad: 0,
                    },
                );
                any = true;
            } else {
                if let Some(slot) = job.draw {
                    unsafe { (*self.table.draws)[slot].out = output };
                } else {
                    output = 0; // another 3D mesh site sharing a draw
                }
                if let Some(slot) = job.mesh {
                    let mesh = unsafe { &mut (*self.table.meshes)[slot] };
                    unsafe { feo_m6_mesh_arena(mesh) };
                    count = mesh.gpu.wrapping_add(C0_MESH_DIM);
                } else if key.words & 7 == 0 {
                    count = record;
                }
                arena.store(
                    j * stride,
                    MaskJob {
                        record,
                        count,
                        output,
                        index: key.index,
                        words: key.words,
                    },
                );
            }
        }
        if !sparse || any {
            let kernel = if sparse { Kernel::Sparse } else { Kernel::Mask };
            self.launch(kernel, arena.gpu, groups as u64, sparse, false);
        }
    }

    fn icb(&mut self, batches: &[Batch], n: usize, icb: &Indirect) -> u32 {
        if n == 0 {
            return 0;
        }
        let stride = size_of::<IcbJob>();
        let jobs_end = 16 + stride * n;
        let ranges_end = jobs_end + (n * 8).next_multiple_of(16);
        let arena = Arena::new(ranges_end + n * 16);
        let jobs = arena.gpu + 16;
        let ranges = arena.gpu + jobs_end as u64;
        let commands = arena.gpu + ranges_end as u64;
        let mut used = 0usize;
        let mut sparse = false;
        for batch in batches.iter().filter(|b| b.icb) {
            let Some((record, count)) = batch.addresses() else {
                continue;
            };
            let k = batch.key;
            let indexed = k.words & 7 == 5;
            let (mut indices, mut len) = (0, 0);
            let mut p = Pages::default();
            let staging = indexed && k.sparse;
            if staging {
                let Some(mapped) = pages(k.ibuf) else {
                    continue;
                };
                p = mapped;
                indices = self.staging.indices;
                len = self.staging.len;
                sparse = true;
            } else if indexed && unsafe { feo_m6_indices(k.ibuf, &mut indices, &mut len) } == 0 {
                continue;
            }
            let range = ranges + used as u64 * 8;
            arena.store(
                16 + used * stride,
                IcbJob {
                    resource: icb.resource,
                    record,
                    count,
                    indices,
                    len,
                    pages: p.gpu,
                    cursor: if staging { self.staging.cursor } else { 0 },
                    dispatch: if staging { self.dispatch } else { 0 },
                    jobs: if staging { self.staging.jobs } else { 0 },
                    range,
                    indirect: commands + used as u64 * 16,
                    icursor: icb.cursor,
                    stride: batch.stride,
                    max: batch.max,
                    prim: batch.prim.into(),
                    ty: if indexed { k.ty.into() } else { 0 },
                    flags: indexed as u32 | ((staging as u32) << 1),
                    page_offset: p.offset,
                    page_count: p.count,
                },
            );
            let r = unsafe { &mut (*self.table.ranges)[batch.slot] };
            r.icb = icb.buffer;
            r.icb_range_gpu = range;
            if staging {
                r.ib_gpu = indices;
                r.ib_len = len;
            }
            used += 1;
            self.total += u64::from(batch.max);
        }
        if used > 0 {
            arena.store(0, [jobs, used as u64]);
            self.launch(
                Kernel::Plan,
                arena.gpu,
                used.div_ceil(64) as u64,
                sparse,
                false,
            );
            for j in 0..used as u64 {
                self.launch(
                    Kernel::Encode,
                    jobs + j * stride as u64,
                    commands + j * 16,
                    false,
                    j == 0,
                );
            }
        }
        used as u32
    }

    fn ranges(&mut self, batches: &[Batch]) {
        for b in batches.iter().filter(|b| !b.icb) {
            let Some((record, count)) = b.addresses() else {
                continue;
            };
            let key = b.key;
            let groups = b.max.div_ceil(64) as u64;
            let bytes = b.max as usize * 48;
            if key.sparse {
                let Some(p) = pages(key.ibuf) else { continue };
                let s = &self.staging;
                let arena = Arena::new(96 + bytes);
                let output = arena.gpu + 96;
                arena.store(
                    0,
                    SparseRange {
                        record,
                        count,
                        output,
                        pages: p.gpu,
                        cursor: s.cursor,
                        dispatch: self.dispatch,
                        jobs: s.jobs,
                        stride: b.stride,
                        max: b.max,
                        words: key.words,
                        width: if key.ty == 1 { 2 } else { 4 },
                        offset: p.offset,
                        count_pages: p.count,
                        pad: 0,
                    },
                );
                let r = unsafe { &mut (*self.table.ranges)[b.slot] };
                r.out = output;
                r.ib_gpu = s.indices;
                r.ib_len = s.len;
                self.launch(Kernel::SparseRange, arena.gpu, groups, true, false);
            } else {
                let arena = Arena::new(48 + bytes);
                let output = arena.gpu + 48;
                arena.store(
                    0,
                    RangeJob {
                        record,
                        count,
                        output,
                        stride: b.stride,
                        max: b.max,
                        words: key.words,
                    },
                );
                unsafe { (*self.table.ranges)[b.slot].out = output };
                self.launch(Kernel::Range, arena.gpu, groups, false, false);
            }
            self.total += u64::from(b.max);
        }
    }

    fn encode(&mut self, q: &Scratch) {
        let sparse = q.jobs.iter().filter(|j| j.key.sparse).count();
        let n = q.batches.iter().filter(|b| b.icb).count();
        let staging = sparse != 0 || q.batches.iter().any(|b| b.key.sparse);
        if staging {
            self.staging = ring::sparse();
        }
        let icb = if n != 0 {
            ring::indirect()
        } else {
            Indirect::default()
        };
        if staging {
            let a = Arena::new(16);
            a.store(0, [0, 1, 1, self.staging.capacity]);
            self.dispatch = a.gpu;
        }
        self.mask(&q.jobs, q.jobs.len() - sparse, false);
        self.mask(&q.jobs, sparse, true);
        let used = self.icb(&q.batches, n, &icb);
        self.ranges(&q.batches);
        if self.sparse {
            let a = Arena::new(24);
            a.store(
                0,
                [
                    self.staging.jobs,
                    self.staging.indices,
                    self.staging.capacity.into(),
                ],
            );
            self.launch(Kernel::Copy, a.gpu, self.dispatch, false, true);
        }
        unsafe {
            feo_m6_done(
                self.metal,
                self.total,
                used,
                icb.capacity,
                if self.sparse { self.staging.len } else { 0 },
            )
        };
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m6_mask(
    table: &Tables,
    replay: &Replay,
    metal: *mut c_void,
    arrays: *const Arrays,
    indexed: *const Indexed,
    multi: *const Multi,
    extra: u32,
    allow: i32,
) -> u64 {
    let prior = table.prior();
    let mut scan = Scan {
        table,
        scratch: SCRATCH.with(Cell::take),
        hull: Span {
            lo: u64::MAX,
            hi: 0,
        },
        programs: replay.programs,
        track: false,
    };
    let (a, i) = unsafe { (arrays.as_ref(), indexed.as_ref()) };
    if let Some(m) = unsafe { multi.as_ref() } {
        let words = if m.ty < 0 { 4 } else { 5 } | extra;
        if let Some((lo, size)) = range(m, (words & 7) as u64 * 4) {
            scan.batch(m, words, allow != 0, lo, size);
        }
    } else {
        scan.visit_draw(
            a,
            i,
            Some(extra),
            replay.current,
            replay.returns,
            replay.depth,
        );
    }
    let lead = !scan.scratch.jobs.is_empty();
    let range_lead = !scan.scratch.batches.is_empty();
    if let Some(m) = unsafe { replay.active.as_ref() }
        && (a.is_some() || i.is_some())
    {
        scan.expand(m, a, i, extra);
    } else {
        scan.scan(replay);
    }
    let mut result = 0;
    if !scan.scratch.jobs.is_empty() || !scan.scratch.batches.is_empty() {
        scan.flush(prior);
        let q = &scan.scratch;
        let mut encoder = Encoder {
            table,
            metal,
            staging: Staging::default(),
            dispatch: 0,
            sparse: false,
            total: q.jobs.len() as u64,
        };
        encoder.encode(q);
        if range_lead {
            let r = unsafe { &(*table.ranges)[q.batches[0].slot] };
            result = if r.out != 0 { r.out } else { r.icb_range_gpu };
        } else if lead && let Some(slot) = q.jobs[0].draw {
            result = unsafe { (*table.draws)[slot].out };
        }
    }
    scan.scratch.jobs.clear();
    scan.scratch.batches.clear();
    scan.scratch.writes.0.clear();
    SCRATCH.set(scan.scratch);
    result
}
