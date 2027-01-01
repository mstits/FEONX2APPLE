// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Index replay on the serialized submission thread. All state pointers refer
//! to driver globals so teardown, invalidation and queued work share one cache.
//! Never hold a mutable borrow of a driver field across a pass end or GPU drain.
use crate::metal_library::{Id, Owned, objc_msgSend, sel_registerName, send};
use core::{ffi::c_void, ptr};

#[repr(C)]
struct Indexed {
    primitive: i32,
    ty: i32,
    count: i32,
    base: i32,
    instance: i32,
    instances: i32,
    buffer: u64,
    indirect: u64,
    count_addr: u64,
    index: i32,
}

#[repr(C)]
struct Multi {
    waits: *mut u64,
    epoch: *mut u64,
    sub: *mut u64,
    addr: *mut u64,
    writer: *mut u64,
    count: *mut u32,
    writes: *const u64,
    serial: *const u64,
    vbuf: *const u64,
    wait: unsafe extern "C-unwind" fn(i32) -> i32,
    span: unsafe extern "C-unwind" fn(u64, u64, u32),
    note: unsafe extern "C-unwind" fn(i32, u64, u32, u32),
    resolve: unsafe extern "C" fn(*const Indexed, *mut Indexed, *mut u32) -> i32,
    site: i32,
    read: u32,
}

unsafe extern "C" {
    static feo_replay_mdi: Multi;
    fn drw_valid() -> i32;
    fn drw_hits(addr: u64, size: u64) -> i32;
    fn drw_hits_backing(addr: u64, size: u64) -> i32;
    fn nvn_sparse_alias(lo: u64, hi: u64) -> i32;
    fn nvn_host_readable(addr: u64, size: u64) -> i32;
    fn mtl_addr_known(addr: u64, size: u64) -> i32;
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn mdi_wait() {
    unsafe {
        let m = &feo_replay_mdi;
        if (m.wait)(m.site) == 0 {
            (m.note)(0, 0, 0, 0);
        }
        let waits = *m.waits;
        *m.waits = waits.wrapping_add(1);
        if waits == 0 {
            (m.note)(1, 0, 0, 0);
        }
    }
}

impl Multi {
    #[inline]
    unsafe fn changed(&self) -> bool {
        unsafe { *self.epoch != *self.writes || *self.sub != *self.serial }
    }

    // A count can be read without another wait if no writes could have
    // changed it. A full record additionally tracks writes to aliases of
    // the backing and the vertex buffer write epoch.
    #[inline]
    unsafe fn sync<const RECORD: bool>(&self, addr: u64) {
        unsafe {
            let len = if RECORD { 20 } else { 4 };
            if drw_valid() != 0
                && (if RECORD {
                    drw_hits_backing(addr, len)
                } else {
                    drw_hits(addr, len)
                }) == 0
                && nvn_sparse_alias(addr, addr.wrapping_add(len)) == 0
            {
                return;
            }
            if self.changed() || (RECORD && *self.writer != u64::MAX && *self.writer != *self.vbuf)
            {
                mdi_wait();
                *self.epoch = *self.writes;
                *self.sub = *self.serial;
                *self.writer = *self.vbuf;
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn mdi_count(addr: u64) -> u32 {
    unsafe {
        let m = &feo_replay_mdi;
        if *m.addr != addr || m.changed() {
            m.sync::<false>(addr);
            let count = if nvn_host_readable(addr, 4) != 0 {
                (addr as *const u32).read_unaligned()
            } else {
                (m.note)(2, addr, 0, 0);
                0
            };
            *m.addr = addr;
            *m.count = count;
        }
        *m.count
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn mdi_live(addr: u64, index: i32) -> i32 {
    i32::from((index as u32) < unsafe { mdi_count(addr) })
}

// Resolve only the range needed from a chunked pool. 0 skips the draw, -1
// asks the caller to use the full indirect path.
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn big_ind_resolve(d: *const Indexed, out: *mut Indexed) -> i32 {
    unsafe {
        let m = &feo_replay_mdi;
        let (count, record) = ((*d).count_addr, (*d).indirect);
        if count != 0 {
            (m.span)(count, 4, m.read);
        }
        (m.span)(record, 20, m.read);
        if count != 0 && mdi_live(count, (*d).index) == 0 {
            return 0;
        }
        m.sync::<true>(record);
        if mtl_addr_known(record, 20) == 0 || nvn_host_readable(record, 20) == 0 {
            return -1;
        }
        let mut words = [0; 5];
        let result = (m.resolve)(d, out, words.as_mut_ptr());
        static mut LOGGED: bool = false;
        if result == 1 && !LOGGED {
            LOGGED = true;
            (m.note)(3, 1u64.wrapping_shl((*d).ty as u32), words[0], words[2]);
        }
        result
    }
}

#[repr(C)]
struct Map {
    addr: u64,
    span: u64,
    pool: u64,
    sparse: u64,
    count: u32,
    pages: Id,
}

#[repr(C)]
struct Sparse {
    maps: *mut Map,
    device: *const Id,
    add: unsafe extern "C-unwind" fn(Id),
    commit: unsafe extern "C-unwind" fn(),
    retire: unsafe extern "C-unwind" fn(Id),
    failed: unsafe extern "C-unwind" fn(u64) -> !,
}

unsafe extern "C" {
    static feo_replay_pages: Sparse;
    fn nvn_sparse_gen() -> u64;
    fn pool_gen_cur() -> u64;
    fn nvn_vpool_mapped_span(addr: u64) -> u64;
    fn nvn_sparse_buffer_pages(addr: u64, span: *mut u64, direct_end: u64) -> *mut *const u8;
    fn free(p: *mut c_void);
    fn objc_storeStrong(slot: *mut Id, object: Id);
}
unsafe extern "C-unwind" {
    fn feo_ix_pages(out: *mut u64, source: *const *const u8, count: u32);
}

impl Sparse {
    #[cold]
    unsafe fn refill(&self, entry: *mut Map, addr: u64, pool: u64, sparse: u64) {
        unsafe {
            let mut span = nvn_vpool_mapped_span(addr);
            let mut count = 0;
            let mut table = Owned(ptr::null_mut());
            if span != 0 {
                let pages = nvn_sparse_buffer_pages(addr, &mut span, 0);
                if !pages.is_null() {
                    let n =
                        (addr.wrapping_add(span).wrapping_add(4095) >> 12).wrapping_sub(addr >> 12);
                    if let Ok(size) = u32::try_from(n) {
                        count = size;
                        table = Owned(
                            send!(*self.device, c"newBufferWithLength:options:", usize => count as usize * 8, usize => 0; Id),
                        );
                        if table.0.is_null() {
                            (self.failed)(n);
                        }
                        feo_ix_pages(send!(table.0, c"contents"; *mut u64), pages, count);
                        (self.add)(table.0);
                        (self.commit)();
                    }
                    free(pages.cast());
                }
            }
            // The previous table may still be referenced by submitted work.
            if !(*entry).pages.is_null() {
                (self.retire)((*entry).pages);
            }
            (*entry).addr = addr;
            (*entry).span = span;
            (*entry).pool = pool;
            (*entry).sparse = sparse;
            (*entry).count = count;
            objc_storeStrong(&raw mut (*entry).pages, table.0);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn sib_pages_for(
    addr: u64,
    gpu: *mut u64,
    off: *mut u32,
    count: *mut u32,
) -> i32 {
    unsafe {
        let sparse = nvn_sparse_gen();
        if sparse == 0 || addr == 0 {
            return 0;
        }
        let pool = pool_gen_cur();
        let k = (addr >> 12).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 60;
        let api = &feo_replay_pages;
        let entry = api.maps.add(k as usize);
        if (*entry).addr != addr || (*entry).pool != pool || (*entry).sparse != sparse {
            api.refill(entry, addr, pool, sparse);
        }
        if (*entry).pages.is_null() || (*entry).count == 0 {
            return 0;
        }
        *gpu = send!((*entry).pages, c"gpuAddress"; u64);
        *off = addr as u32 & 4095;
        *count = (*entry).count;
        1
    }
}

const _: () = {
    assert!(size_of::<Indexed>() == 56 && size_of::<Multi>() == 112);
    assert!(size_of::<Sparse>() == 48 && size_of::<Map>() == 48);
};

// Index assembly and widening. The three cached kernels live across submissions,
// just as the driver's lazy static pipelines do. Only first use compiles them.
use crate::metal_library::{objc_getClass, string};
use core::{
    ffi::{CStr, c_char},
    sync::atomic::{AtomicU32, Ordering},
};

type Text = *const c_char;
type Action = unsafe extern "C-unwind" fn();
type Open = unsafe extern "C-unwind" fn() -> Id;

#[repr(C)]
struct Batch {
    entries: Id,
    count: *mut i32,
    epoch: *mut u64,
    sub: *mut u64,
    writer: *mut u64,
    runs: *mut u64,
    draws: *mut u64,
    splits: *mut u64,
}

#[repr(C)]
struct Compute {
    indirect: Batch,
    wide: Batch,
    restart: Batch,
    render: *const Id,
    table: *const Id,
    device: *const Id,
    vbuf: *const u64,
    writes: *const u64,
    serial: *const u64,
    chunked: *const AtomicU32,
    blit_ct: *mut i32,
    library: unsafe extern "C-unwind" fn(Text, *mut Id) -> Id,
    record: unsafe extern "C-unwind" fn(Id) -> Id,
    begin: Open,
    end: unsafe extern "C-unwind" fn(Id),
    dispatch: Open,
    bind: unsafe extern "C-unwind" fn(Id, u64, usize, Text, i32),
    close: Action,
    dirty: Action,
    arena: unsafe extern "C-unwind" fn(usize, *mut Id) -> Arena,
    debug: unsafe extern "C-unwind" fn(*const Conversion, Id, usize),
    error: unsafe extern "C-unwind" fn(Text, Id, Text),
    split: unsafe extern "C-unwind" fn(Text, Text),
    compact: unsafe extern "C-unwind" fn(Id, i32),
    first: unsafe extern "C-unwind" fn(Text, i32, Text),
    totals: unsafe extern "C-unwind" fn(Text, u64, u64, u64, i32),
}

#[repr(C)]
struct Conversion {
    record: u64,
    buffer: u64,
    primitive: i32,
    ty: i32,
    args: u64,
    indices: u64,
    len: u32,
}

#[repr(C)]
struct Arena {
    off: usize,
    cpu: *mut u8,
    gpu: u64,
}

#[repr(C)]
struct Encoder {
    encoder: Id,
    table: Id,
    arrays: Id,
    elements: Id,
}

#[repr(C)]
struct Size(usize, usize, usize);

unsafe extern "C" {
    static feo_replay_compute: Compute;
    fn objc_retain(obj: Id) -> Id;
    fn getenv(key: Text) -> *mut c_char;
    fn atoi(text: Text) -> i32;
    fn feo_m1_compile(kind: i32, object: Id, name: Id, values: Id, out: *mut Id) -> Id;
}

unsafe extern "C-unwind" {
    fn feo_m6_ix_batch(
        entries: Id,
        count: *mut i32,
        epoch: *mut u64,
        sub: *mut u64,
        writer: *mut u64,
        draw: Id,
        indexed: *const Indexed,
        mode: u32,
    ) -> i32;
    fn feo_m6_ix_restart(cache: Id, indexed: *const Indexed, gpu: *mut u64, first: *mut Id) -> i32;
    fn feo_m6_ix_land();
    fn feo_ix_indirect(entries: *mut Conversion, count: i32, arena: Arena, encoder: *const Encoder);
    fn feo_ix_wide(entries: Id, count: i32, arena: Arena, encoder: *const Encoder);
    fn feo_ix_arena(size: usize) -> Arena;
    fn big_prepare_addr(addr: u64, why: Text);
    fn enc_c_dispatch(encoder: Id, groups: Size, threads: Size);
}

struct Pass {
    library: &'static CStr,
    functions: &'static [&'static CStr],
    origin: &'static CStr,
    name: &'static CStr,
    reason: &'static CStr,
    fallback: &'static CStr,
}

const INDIRECT: Pass = Pass {
    library: c"ixc",
    functions: &[c"ixc_arrays", c"ixc_expand"],
    origin: c"ixc_run",
    name: c"indirect draw conversion",
    reason: c"records for quads / fans / 8-bit indices become indexed indirect arguments in a compute pass before the render pass",
    fallback: c" (indirect draws of quads / fans / 8-bit indices are skipped)",
};
const WIDE: Pass = Pass {
    library: c"wide",
    functions: &[c"wide_u8"],
    origin: c"wide_run",
    name: c"8-bit index GPU expansion",
    reason: c"the indices have GPU-side writes in this submission; a compute pass expands them to 16 bits before the render pass",
    fallback: c" (the CPU expands them as before)",
};
const RESTART: Pass = Pass {
    library: c"prim_restart",
    functions: &[c"prim_restart_tri"],
    origin: c"trst_run",
    name: c"primitive assembly on GPU",
    reason: c"triangle lists with restart or quad strips",
    fallback: c"",
};

#[derive(Clone, Copy)]
struct Kernel {
    pipelines: [Id; 2],
    table: Id,
}

impl Kernel {
    #[cold]
    unsafe fn load(pass: &Pass) -> Self {
        unsafe {
            let api = &feo_replay_compute;
            let mut error = ptr::null_mut();
            let mut kernel = Self {
                pipelines: [ptr::null_mut(); 2],
                table: ptr::null_mut(),
            };
            let lib = Owned(objc_retain((api.library)(
                pass.library.as_ptr(),
                &mut error,
            )));
            if !lib.0.is_null() {
                for (name, slot) in pass.functions.iter().zip(&mut kernel.pipelines) {
                    let function =
                        Owned(send!(lib.0, c"newFunctionWithName:", Id => string(name); Id));
                    if !function.0.is_null() {
                        // feo_m1_compile returns a retained pipeline.
                        *slot = feo_m1_compile(
                            0,
                            function.0,
                            ptr::null_mut(),
                            ptr::null_mut(),
                            &mut error,
                        );
                    }
                }
            }
            if kernel.pipelines[..pass.functions.len()]
                .iter()
                .all(|p| !p.is_null())
            {
                let desc = Owned(
                    send!(objc_getClass(c"MTL4ArgumentTableDescriptor".as_ptr()), c"new"; Id),
                );
                send!(desc.0, c"setMaxBufferBindCount:", usize => 1; ());
                let table = Owned(
                    send!(*api.device, c"newArgumentTableWithDescriptor:error:", Id => desc.0, *mut Id => &mut error; Id),
                );
                kernel.table = (api.record)(table.0);
            }
            if kernel.table.is_null() {
                (api.error)(pass.name.as_ptr(), error, pass.fallback.as_ptr());
            }
            kernel
        }
    }

    #[inline]
    unsafe fn get(cache: *mut Option<Self>, pass: &Pass) -> Option<Self> {
        unsafe {
            // A failed pipeline is cached too. Repeated unsupported draws
            // must not recompile a broken shader.
            let k = match *cache {
                Some(k) => k,
                None => {
                    let k = Self::load(pass);
                    *cache = Some(k);
                    k
                }
            };
            (!k.table.is_null()).then_some(k)
        }
    }

    unsafe fn begin(self, open: Open, single: bool) -> (Owned, Encoder) {
        unsafe {
            let ce = Owned(objc_retain(open()));
            send!(ce.0, c"setArgumentTable:", Id => self.table; ());
            let [arrays, elements] = self.pipelines;
            if single {
                send!(ce.0, c"setComputePipelineState:", Id => arrays; ());
            }
            let encoder = Encoder {
                encoder: ce.0,
                table: self.table,
                arrays,
                elements,
            };
            (ce, encoder)
        }
    }
}

impl Batch {
    #[inline]
    unsafe fn split(&self, pass: &Pass) {
        unsafe {
            let api = &feo_replay_compute;
            if !(*api.render).is_null() {
                *self.splits = (*self.splits).wrapping_add(1);
                (api.split)(pass.name.as_ptr(), pass.origin.as_ptr());
            }
        }
    }

    unsafe fn collect(&self, draw: Id, indexed: *const Indexed, mode: u32) -> (usize, i32) {
        unsafe {
            let start = feo_m6_ix_batch(
                self.entries,
                self.count,
                self.epoch,
                self.sub,
                self.writer,
                draw,
                indexed,
                mode,
            );
            (start as usize, *self.count - start)
        }
    }

    unsafe fn finish(&self, pass: &Pass, n: i32, first: Id) {
        unsafe {
            let api = &feo_replay_compute;
            (api.dirty)();
            let has_draws = !self.draws.is_null();
            if has_draws {
                *self.draws = (*self.draws).wrapping_add(n as u64);
            }
            if *self.writer == u64::MAX {
                *self.writer = *api.vbuf;
            }
            if !first.is_null() {
                (api.compact)(first, n);
            }
            let runs = *self.runs;
            *self.runs = runs.wrapping_add(1);
            if runs == 0 {
                (api.first)(pass.name.as_ptr(), n, pass.reason.as_ptr());
            } else if (*self.runs).is_multiple_of(3600) {
                let draws = if has_draws { *self.draws } else { 0 };
                (api.totals)(
                    pass.name.as_ptr(),
                    *self.runs,
                    draws,
                    *self.splits,
                    has_draws.into(),
                );
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_ix_encode(
    enc: *const Encoder,
    gpu: u64,
    kind: i32,
    groups: usize,
    width: usize,
) {
    unsafe {
        let e = &*enc;
        let name = if kind == 2 {
            c"wide index table slot"
        } else {
            c"index conversion table slot"
        };
        (feo_replay_compute.bind)(e.table, gpu, 0, name.as_ptr(), 0);
        if kind != 2 {
            let state = if kind == 0 { e.arrays } else { e.elements };
            send!(e.encoder, c"setComputePipelineState:", Id => state; ());
        }
        enc_c_dispatch(e.encoder, Size(groups, 1, 1), Size(width, 1, 1));
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn ixc_run(draw: Id, indexed: *const Indexed) {
    static mut CACHE: Option<Kernel> = None;
    static mut LOG: i32 = -1;
    unsafe {
        let Some(kernel) = Kernel::get(&raw mut CACHE, &INDIRECT) else {
            return;
        };
        let api = &feo_replay_compute;
        let batch = &api.indirect;
        let (start, _) = batch.collect(draw, indexed, 1);
        // Even an empty indirect batch ends an open pass. Re-read the count
        // after the split, which can flush queued writes.
        batch.split(&INDIRECT);
        (api.close)();
        let n = *batch.count - start as i32;
        if n <= 0 {
            return;
        }
        let entries = batch.entries.cast::<Conversion>().add(start);
        if (*api.chunked).load(Ordering::Relaxed) != 0 {
            for i in 0..n as usize {
                let e = entries.add(i);
                if (*e).ty >= 0 {
                    big_prepare_addr((*e).buffer, c"indirect index buffer (ixc)".as_ptr());
                }
            }
        }
        let mut buffer = Owned(ptr::null_mut());
        let args = (api.arena)(n as usize * (32 + 24), &mut buffer.0);
        let off = args.off;
        let (ce, encoder) = kernel.begin(api.begin, false);
        feo_ix_indirect(entries, n, args, &encoder);
        (api.end)(ce.0);
        batch.finish(&INDIRECT, n, ptr::null_mut());

        if LOG < 0 {
            let v = getenv(c"DM_NVN_IXCLOG".as_ptr());
            LOG = if v.is_null() { 0 } else { atoi(v) };
        }
        for i in 0..n as usize {
            if LOG <= 0 {
                break;
            }
            let entry = entries.add(i);
            if (*entry).args != 0 {
                LOG -= 1;
                (api.debug)(entry, buffer.0, off + i * 32);
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn wide_run(indexed: *const Indexed) {
    static mut CACHE: Option<Kernel> = None;
    unsafe {
        let Some(kernel) = Kernel::get(&raw mut CACHE, &WIDE) else {
            return;
        };
        let api = &feo_replay_compute;
        let batch = &api.wide;
        let (start, n) = batch.collect(ptr::null_mut(), indexed, 2);
        if n <= 0 {
            return;
        }
        batch.split(&WIDE);
        (api.close)();
        let jobs = feo_ix_arena(n as usize * 24);
        let (ce, encoder) = kernel.begin(api.begin, true);
        feo_ix_wide(batch.entries.byte_add(start * 24), n, jobs, &encoder);
        (api.end)(ce.0);
        batch.finish(&WIDE, n, ptr::null_mut());
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn trst_run(indexed: *const Indexed) -> Id {
    static mut CACHE: Option<Kernel> = None;
    unsafe {
        let Some(kernel) = Kernel::get(&raw mut CACHE, &RESTART) else {
            return ptr::null_mut();
        };
        let api = &feo_replay_compute;
        let batch = &api.restart;
        if !indexed.is_null() {
            batch.split(&RESTART);
            // Deferred updates must land before reading aliased indices.
            feo_m6_ix_land();
        }
        let mut jobs = 0;
        let mut first = ptr::null_mut();
        let n = feo_m6_ix_restart(batch.entries, indexed, &mut jobs, &mut first);
        if n == 0 {
            return first;
        }
        let (ce, _) = kernel.begin(api.dispatch, true);
        (api.bind)(
            kernel.table,
            jobs,
            0,
            c"triangle-list restart table slot".as_ptr(),
            0,
        );
        enc_c_dispatch(ce.0, Size(n as usize, 1, 1), Size(256, 1, 1));
        // Restore the shared copy encoder's argument table, leaving it open.
        send!(ce.0, c"setArgumentTable:", Id => *api.table; ());
        *api.blit_ct = 1;
        batch.finish(&RESTART, n, first);
        if indexed.is_null() {
            ptr::null_mut()
        } else {
            first
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn trst_prescan() {
    static mut VERSION: (u64, u64) = (u64::MAX, 0);
    unsafe {
        let api = &feo_replay_compute;
        let next = (*api.writes, *api.serial);
        if *api.restart.runs != 0 && VERSION != next {
            VERSION = next;
            trst_run(ptr::null());
        }
    }
}

const _: () = {
    assert!(size_of::<Compute>() == 376 && size_of::<Encoder>() == 32);
    assert!(size_of::<Arena>() == 24 && size_of::<Conversion>() == 48);
    assert!(size_of::<Size>() == 24);
};

// A draw split across attachments must contribute exactly one visibility
// sample. Count its last active face so the encoder never ends slot zero
// in disabled mode, which can discard the count on Metal 4.
#[repr(C)]
struct Slot {
    buffer: Id,
    index: u32,
}

#[repr(C)]
struct WideEntry {
    buffer: u64,
    count: i32,
    gpu: u64,
}

#[repr(C)]
struct Faces {
    count: *const i32,
    physical: *const i32,
    layers: *const u8,
    pipelines: *const Id,
    current: *mut Id,
    basic: *const Id,
    merged: *const [Id; 8],
    counting: *const i32,
    need: *const i32,
    attached: *const i32,
    vis: *mut i32,
    used: *mut u32,
    slot: *mut i32,
    pass: *mut u64,
    serial: *const u64,
    buffer: *const Id,
    slots: *mut *mut Slot,
    len: *mut i32,
    cap: *mut i32,
    wants: unsafe extern "C-unwind" fn(*const Indexed) -> i32,
    find: unsafe extern "C-unwind" fn(*const Indexed) -> *const WideEntry,
    error: unsafe extern "C-unwind" fn(i32),
}

unsafe extern "C" {
    static feo_replay_faces: Faces;
    fn feo_res_resize(data: Id, size: usize, reason: Text) -> Id;
}
unsafe extern "C-unwind" {
    fn feo_m6_f_indices(indexed: *const Indexed, wide: u64, gpu: *mut u64, len: *mut u64) -> i32;
    fn enc_r_visibility(encoder: Id, mode: u64, offset: u64);
    fn enc_r_pso(encoder: Id, ps: Id);
    fn enc_r_draw(encoder: Id, primitive: u64, first: u64, count: u64);
    fn enc_r_draw_indexed(
        encoder: Id,
        primitive: u64,
        count: u64,
        ty: u64,
        gpu: u64,
        len: u64,
        instances: u64,
        vertex: i64,
        base: u64,
    );
}

impl Faces {
    unsafe fn visibility(&self, encoder: Id) {
        unsafe {
            let slot = *self.used;
            if slot >= 8192 {
                (self.error)(0);
                return;
            }
            *self.used += 1;
            *self.slot = slot as i32;
            *self.pass = *self.serial;
            if *self.len == *self.cap {
                *self.cap = if *self.cap == 0 { 64 } else { *self.cap * 2 };
                *self.slots = feo_res_resize(
                    (*self.slots).cast(),
                    *self.cap as usize * size_of::<Slot>(),
                    c"the visibility slots".as_ptr(),
                )
                .cast();
            }
            // vis_post or the submission teardown consumes the +1 buffer.
            (*self.slots).add(*self.len as usize).write(Slot {
                buffer: objc_retain(*self.buffer),
                index: slot,
            });
            *self.len += 1;
            enc_r_visibility(encoder, 2, slot as u64 * 8);
            *self.vis = slot as i32 + 1;
        }
    }
}

#[repr(C)]
struct DrawPrefix {
    primitive: i32,
    first: i32,
    count: i32,
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn fsp_encode(
    encoder: Id,
    primitive: u64,
    draw: *const DrawPrefix,
    indexed: *const Indexed,
) {
    unsafe {
        let f = &feo_replay_faces;
        let (mut gpu, mut len) = (0, 0);
        if !indexed.is_null() {
            let wide = if (*indexed).ty == 0 && (f.wants)(indexed) != 0 {
                (f.find)(indexed).as_ref().map_or(0, |entry| entry.gpu)
            } else {
                0
            };
            if feo_m6_f_indices(indexed, wide, &mut gpu, &mut len) == 0 {
                (f.error)(1);
                return;
            }
        }
        let n = *f.count as usize;
        let mut last = None;
        if *f.counting != 0 && *f.need != 0 && *f.attached != 0 {
            last = (0..n).rfind(|&i| !(*f.pipelines.add(i)).is_null());
            if last.is_some_and(|i| i > 0) && *f.vis != 0 {
                enc_r_visibility(encoder, 0, 0);
                *f.vis = 0;
            }
        }
        let maps = if *f.physical == 0 {
            f.basic
        } else {
            f.merged.add(*f.physical as usize).cast()
        };
        for i in 0..n {
            let ps = *f.pipelines.add(i);
            if ps.is_null() {
                continue;
            }
            if Some(i) == last {
                f.visibility(encoder);
            }
            if ps != *f.current {
                enc_r_pso(encoder, ps);
                *f.current = ps;
            }
            send!(encoder,c"setColorAttachmentMap:",Id => *maps.add(i);());
            let view = [0u32, *f.layers.add(i) as u32];
            send!(encoder,c"setVertexAmplificationCount:viewMappings:",usize=>1,*const u32=>view.as_ptr();());
            if indexed.is_null() {
                enc_r_draw(
                    encoder,
                    primitive,
                    (*draw).first as u64,
                    (*draw).count as u64,
                );
            } else {
                let ty = u64::from((*indexed).ty as u32 > 1);
                enc_r_draw_indexed(
                    encoder,
                    primitive,
                    (*indexed).count as u64,
                    ty,
                    gpu,
                    len,
                    1,
                    (*indexed).base as i64,
                    (*indexed).instance as u64,
                );
            }
        }
    }
}

const _: () = {
    assert!(size_of::<Slot>() == 16 && size_of::<WideEntry>() == 24);
    assert!(size_of::<Faces>() == 176);
};
