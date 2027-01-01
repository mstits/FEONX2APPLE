// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Metal draw replay. All caches, arenas and borrowed encoders belong to
//! the submit thread. Calls into the host are synchronous. No mapped
//! storage, shader or encoder escapes the replay call.

use core::{
    ffi::{c_char, c_void},
    mem::{MaybeUninit, offset_of},
    ptr, slice,
};

type Encoder = *mut c_void;

#[repr(C)]
struct Draw {
    prim: i32,
    first: i32,
    count: i32,
    instances: i32,
    base_instance: i32,
    indirect: u64,
    counter: u64,
    index: i32,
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
    buffer: u64,
    indirect: u64,
    counter: u64,
    index: i32,
    pad: MaybeUninit<i32>,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Restart {
    on: u32,
    index: u32,
}

#[repr(C)]
struct Arena {
    offset: usize,
    cpu: *mut u8,
    gpu: u64,
}

#[repr(C)]
struct Converted {
    record: u64,
    buffer: u64,
    prim: i32,
    ty: i32,
    args: u64,
    gpu: u64,
    bytes: u32,
}

#[repr(C)]
struct Compacted {
    key: [MaybeUninit<u8>; 56],
    gpu: u64,
    args: u64,
}

#[repr(C)]
struct Widened {
    buffer: u64,
    count: i32,
    gpu: u64,
}

// The host may record commands for delayed replay. Use its existing encoding
// functions so recording, address checks and per-encoder counters agree.
#[repr(C)]
struct Issue {
    arrays: unsafe extern "C-unwind" fn(Encoder, usize, usize, usize),
    instanced: unsafe extern "C-unwind" fn(Encoder, usize, usize, usize, usize, usize),
    indirect: unsafe extern "C-unwind" fn(Encoder, usize, u64),
    indexed:
        unsafe extern "C-unwind" fn(Encoder, usize, usize, usize, u64, usize, usize, isize, usize),
    indexed_indirect: unsafe extern "C-unwind" fn(Encoder, usize, usize, u64, usize, u64),
    chain: unsafe extern "C-unwind" fn(u64, i32, usize, usize, u64, u64),
    converted: unsafe extern "C-unwind" fn(*const Draw, *const Indexed) -> *const Converted,
    strip: unsafe extern "C-unwind" fn(*const Draw, *const Indexed, *mut u64) -> u32,
    prepared: unsafe extern "C-unwind" fn(*const Compacted) -> i32,
    source: unsafe extern "C-unwind" fn(*const Indexed, i32) -> *const u8,
    has_marker: unsafe extern "C-unwind" fn(*const Indexed, *const u8, i32, u32) -> i32,
    wide: unsafe extern "C-unwind" fn(*const Indexed) -> *const Widened,
    gpu: unsafe extern "C-unwind" fn(u64, u64, *mut u64, *mut u64, *const c_char) -> i32,
}

const SHORT: usize = 0;
const WORD: usize = 1;

unsafe extern "C" {
    static feo_draw_api: Issue;
    fn nvn_expand_primitive(
        dst: *mut u32,
        src: *const u8,
        count: u32,
        bytes: u32,
        prim: u32,
        restart: i32,
        index: u32,
    ) -> u32;
    fn trst_capacity(prim: i32, count: u32) -> usize;
}

unsafe extern "C-unwind" {
    fn feo_ix_pending(addr: u64, bytes: u64) -> i32;
    fn feo_ix_arena(size: usize) -> Arena;
    fn feo_draw_shared(prim: i32, length: *mut usize) -> u64;
    fn feo_draw_source(addr: u64, bytes: u64) -> *const u8;
    fn feo_draw_note(code: i32, arg: i32, address: u64);
    fn ixc_wanted(draw: *const c_void, indexed: *const c_void) -> i32;
    fn mtl_gpu_addr(
        addr: u64,
        len: u64,
        buffer: *mut *mut c_void,
        off: *mut u64,
        gpu: *mut u64,
    ) -> i32;
    fn trst_active_for(indexed: *const Indexed, restart: Restart) -> i32;
    fn feo_ix_wide_wanted(indexed: *const c_void, restart: Restart) -> i32;
}

#[derive(Clone, Copy)]
struct Target {
    encoder: Encoder,
    primitive: usize,
}

impl Target {
    fn expanded(self, draw: &Indexed, gpu: u64, count: u32, ty: usize) {
        if count == 0 {
            return;
        }
        let instances = if draw.instances != 0 {
            draw.instances
        } else {
            1
        };
        unsafe {
            (feo_draw_api.indexed)(
                self.encoder,
                self.primitive,
                count as usize,
                ty,
                gpu,
                (count as usize) << (ty + 1),
                instances as usize,
                draw.base as isize,
                draw.base_instance as usize,
            );
        }
    }

    fn compacted(self, prim: i32, draw: &Indexed, tr: *const Compacted) -> bool {
        if unsafe { (feo_draw_api.prepared)(tr) } == 0 {
            return false;
        }
        unsafe {
            let bytes = trst_capacity(prim, draw.count as u32) * 4;
            (feo_draw_api.indexed_indirect)(
                self.encoder,
                self.primitive,
                WORD,
                (*tr).gpu,
                bytes,
                (*tr).args,
            );
        }
        true
    }

    // Native array records carry four words and indexed records carry five.
    // A masked range already points at the GPU argument record. Only native
    // masked draws can chain to the next draw of the same pass.
    fn indirect(self, prim: i32, dw: *const Draw, di: *const Indexed, range: Masked, chain: bool) {
        let array = unsafe { dw.as_ref() };
        let ind = array.map_or_else(|| unsafe { (*di).indirect }, |d| d.indirect);
        let api = unsafe { &feo_draw_api };
        if unsafe { ixc_wanted(dw.cast(), di.cast()) } != 0 {
            if let Some(e) = unsafe { (api.converted)(dw, di).as_ref() }.filter(|e| e.args != 0) {
                unsafe {
                    (api.indexed_indirect)(
                        self.encoder,
                        self.primitive,
                        WORD,
                        e.gpu,
                        e.bytes as usize,
                        e.args,
                    );
                }
            } else {
                unsafe { feo_draw_note(1, prim, ind) };
            }
            return;
        }
        let mut args = range.out;
        if args == 0 {
            let (mut buffer, mut offset) = (ptr::null_mut(), 0);
            let bytes = if array.is_some() { 16 } else { 20 };
            if unsafe { mtl_gpu_addr(ind, bytes, &mut buffer, &mut offset, &mut args) } == 0 {
                unsafe { feo_draw_note(2, 0, ind) };
                return;
            }
        }
        if let Some(d) = array {
            unsafe {
                (api.indirect)(self.encoder, self.primitive, args);
                if chain && range.out != 0 {
                    (api.chain)(d.counter, d.index, self.primitive, WORD, 0, 0);
                }
            }
            return;
        }
        let d = unsafe { &*di };
        let mut gpu = range.gpu;
        let mut bytes = range.bytes;
        if (range.out == 0 || gpu == 0)
            && unsafe {
                (api.gpu)(
                    d.buffer,
                    u64::MAX,
                    &mut gpu,
                    &mut bytes,
                    c"indirect index buffer".as_ptr(),
                )
            } == 0
        {
            unsafe { feo_draw_note(3, 0, d.buffer) };
            return;
        }
        let ty = usize::from(d.ty != 1);
        unsafe {
            (api.indexed_indirect)(self.encoder, self.primitive, ty, gpu, bytes as usize, args);
            if range.out != 0 && chain && d.counter != 0 {
                (api.chain)(d.counter, d.index, self.primitive, ty, gpu, bytes);
            }
        }
    }

    fn direct(self, prim: i32, d: &Draw) {
        let api = unsafe { &feo_draw_api };
        if matches!(prim, 6 | 7) {
            let mut bytes = 0;
            let gpu = unsafe { feo_draw_shared(prim, &mut bytes) };
            let count = triangle_count(prim, d.count) as usize * 3;
            if count != 0 {
                unsafe {
                    (api.indexed)(
                        self.encoder,
                        self.primitive,
                        count,
                        WORD,
                        gpu,
                        bytes,
                        d.instances.max(1) as usize,
                        d.first as isize,
                        d.base_instance as usize,
                    );
                }
            }
        } else if d.count != 0 {
            unsafe {
                if d.instances > 1 || d.base_instance != 0 {
                    (api.instanced)(
                        self.encoder,
                        self.primitive,
                        d.first as usize,
                        d.count as usize,
                        d.instances.max(1) as usize,
                        d.base_instance as usize,
                    );
                } else {
                    (api.arrays)(
                        self.encoder,
                        self.primitive,
                        d.first as usize,
                        d.count as usize,
                    );
                }
            }
        }
    }

    // Splitting at the restart index happens before base-vertex addition.
    // The worst-case unrestarted triangle list sizes the CPU reservation.
    fn expand(
        self,
        d: &Indexed,
        prim: u32,
        src: *const u8,
        width: u32,
        words: usize,
        restart: Restart,
    ) {
        let arena = unsafe { feo_ix_arena((words * 4).next_multiple_of(16)) };
        let count = unsafe {
            nvn_expand_primitive(
                arena.cpu.cast(),
                src,
                d.count as u32,
                width,
                prim,
                restart.on as i32,
                restart.index,
            )
        };
        self.expanded(d, arena.gpu, count, WORD);
    }

    fn indexed(self, prim: i32, d: &Indexed, tr: *const Compacted, restart: Restart) {
        let api = unsafe { &feo_draw_api };
        let width = match d.ty {
            0 => 1,
            1 => 2,
            _ => 4,
        };
        let bytes = (d.count as u64).wrapping_mul(width as u64);
        if matches!(prim, 6 | 7) {
            let n = triangle_count(prim, d.count);
            if n != 0
                && let Some(src) = source(d.buffer, bytes, 4)
            {
                self.expand(d, prim as u32, src, width, n as usize * 3, restart);
            }
            return;
        }
        if unsafe { trst_active_for(d, restart) } != 0 {
            if self.compacted(prim, d, tr) {
                return;
            }
            let src = unsafe { (api.source)(d, 1) };
            if src.is_null() {
                unsafe { feo_draw_note(5, d.count, d.buffer) };
            } else if unsafe { (api.has_marker)(d, src, width as i32, restart.index) } != 0 {
                self.expand(
                    d,
                    4,
                    src,
                    width,
                    d.count as usize,
                    Restart { on: 1, ..restart },
                );
                return;
            }
        }
        if d.ty == 0 {
            if d.count <= 0 {
                return;
            }
            if matches!(prim, 3 | 5 | 11 | 13) {
                unsafe { feo_draw_note(6, prim, 0) };
            }
            if unsafe { feo_ix_wide_wanted(ptr::from_ref(d).cast(), restart) } != 0
                && let Some(e) = unsafe { (api.wide)(d).as_ref() }.filter(|e| e.gpu != 0)
            {
                self.expanded(d, e.gpu, d.count as u32, SHORT);
                return;
            }
            if let Some(src) = source(d.buffer, bytes, 7) {
                let n = d.count as usize;
                let arena = unsafe { feo_ix_arena((n * 2).next_multiple_of(16)) };
                unsafe { widen(src, arena.cpu.cast(), n) };
                self.expanded(d, arena.gpu, d.count as u32, SHORT);
            }
            return;
        }
        let (mut gpu, mut len) = (0, 0);
        if unsafe { (api.gpu)(d.buffer, bytes, &mut gpu, &mut len, ptr::null()) } == 0 {
            unsafe { feo_draw_note(0, 0, 0) };
        } else if d.count != 0 {
            let instances = if d.instances != 0 { d.instances } else { 1 };
            unsafe {
                (api.indexed)(
                    self.encoder,
                    self.primitive,
                    d.count as usize,
                    usize::from(d.ty != 1),
                    gpu,
                    len as usize,
                    instances as usize,
                    d.base as isize,
                    d.base_instance as usize,
                );
            }
        }
    }
}

fn triangle_count(prim: i32, count: i32) -> u32 {
    let n = count.max(0) as u32;
    if prim == 7 {
        (n / 4) * 2
    } else {
        n.saturating_sub(2)
    }
}

fn source(buffer: u64, bytes: u64, warning: i32) -> Option<*const u8> {
    let src = unsafe { feo_draw_source(buffer, bytes) };
    if src.is_null() {
        unsafe { feo_draw_note(0, 0, 0) };
        return None;
    }
    if unsafe { feo_ix_pending(buffer, bytes) } != 0 {
        unsafe { feo_draw_note(warning, 0, 0) };
    }
    Some(src)
}

// The arena destination has no initialized contents. Raw stores allow
// autovectorization without borrowing the source across a host callback.
unsafe fn widen(src: *const u8, dst: *mut u16, count: usize) {
    for i in 0..count {
        unsafe { dst.add(i).write((*src.add(i)).into()) };
    }
}

#[derive(Default, Clone, Copy)]
#[repr(C)]
struct Masked {
    out: u64,
    gpu: u64,
    bytes: u64,
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_draw_issue(
    encoder: Encoder,
    primitive: usize,
    prim: i32,
    dw: *const Draw,
    di: *const Indexed,
    tr: *const Compacted,
    range: Masked,
    chain: i32,
    restart: Restart,
) {
    let target = Target { encoder, primitive };
    let array = unsafe { dw.as_ref() };
    let indexed = unsafe { di.as_ref() };
    if array.is_some_and(|d| d.indirect != 0) || indexed.is_some_and(|d| d.indirect != 0) {
        target.indirect(prim, dw, di, range, chain != 0);
    } else if prim == 8 {
        if indexed.is_some_and(|d| target.compacted(prim, d, tr)) {
            return;
        }
        let mut gpu = 0;
        let count = unsafe { (feo_draw_api.strip)(dw, di, &mut gpu) };
        if count != 0 {
            let (instances, base, first) = if let Some(d) = array {
                (d.instances, d.first, d.base_instance)
            } else if let Some(d) = indexed {
                (d.instances, d.base, d.base_instance)
            } else {
                return;
            };
            unsafe {
                (feo_draw_api.indexed)(
                    encoder,
                    primitive,
                    count as usize,
                    WORD,
                    gpu,
                    count as usize * 4,
                    instances.max(1) as usize,
                    base as isize,
                    first as usize,
                );
            }
        }
    } else if let Some(d) = array {
        target.direct(prim, d);
    } else if let Some(d) = indexed {
        target.indexed(prim, d, tr, restart);
    }
}

const _: () = {
    assert!(size_of::<Draw>() == 48 && offset_of!(Draw, indirect) == 24);
    assert!(size_of::<Indexed>() == 56 && offset_of!(Indexed, buffer) == 24);
    assert!(size_of::<Restart>() == 8 && size_of::<Arena>() == 24);
    assert!(size_of::<Converted>() == 48 && size_of::<Widened>() == 24);
    assert!(size_of::<Compacted>() == 72 && offset_of!(Compacted, gpu) == 56);
    assert!(size_of::<Issue>() == 104 && size_of::<Masked>() == 24);
};

#[repr(C)]
struct Multi {
    indirect: u64,
    counter: u64,
    buffer: u64,
    stride: i64,
    max: i32,
    prim: i32,
    ty: i32,
}

#[repr(C)]
#[derive(Default)]
struct Prepared {
    range: Masked,
    commands: *mut c_void,
    command_range: u64,
}

#[repr(C)]
#[derive(Default)]
struct Chain {
    encoder: Encoder,
    primitive: usize,
    ty: usize,
    gpu: u64,
    bytes: u64,
}

// Keep global writes visible to nested draw callbacks. In particular the
// first draw of a range can reject an ICB, prepare a chain, or end the pass.
#[repr(C)]
struct MultiApi {
    updates: unsafe extern "C-unwind" fn(),
    has_clears: *const i32,
    wanted: unsafe extern "C-unwind" fn(*const Draw, *const Indexed) -> i32,
    sparse: unsafe extern "C-unwind" fn(u64) -> i32,
    run: unsafe extern "C-unwind" fn(*const Multi, u32, i32) -> u64,
    count: unsafe extern "C-unwind" fn(u64) -> u32,
    draw: unsafe extern "C-unwind" fn(*const Draw, *const Indexed),
    mesh: unsafe extern "C-unwind" fn(u64, u32),
    current: *mut *const Multi,
    out: *mut u64,
    words: *mut u32,
    gpu: *mut u64,
    bytes: *mut u64,
    reject: *mut i32,
    next: *mut *const u8,
    next_mesh: *mut *const u8,
    masked_calls: *mut u64,
    masked: *mut u64,
    counted_calls: *mut u64,
    counted: *mut u64,
    icb_calls: *mut u64,
    icb_max: *mut u64,
    draws: *mut u64,
    fast: *mut u64,
    pass_bar: *mut u64,
    barrier: *const u64,
}

unsafe extern "C" {
    static feo_multi_api: MultiApi;
    fn mdx_multi_span(
        ind: u64,
        stride: i64,
        count: u32,
        width: u64,
        lo: *mut u64,
        span: *mut u64,
    ) -> i32;
}

unsafe extern "C-unwind" {
    fn feo_ix_big(addr: u64) -> i32;
    fn feo_lc_range(lo: u64, hi: u64);
    fn feo_lc_storage_all();
    fn feo_multi_extra(array: *const Draw, indexed: *const Indexed) -> u32;
    fn feo_multi_icb_ok(m: *const Multi, words: u32) -> i32;
    fn feo_multi_icb(commands: *mut c_void, range: u64);
    fn feo_multi_chain(counter: u64, chain: *mut Chain) -> i32;
    fn feo_multi_find(
        m: *const Multi,
        words: u32,
        buffer: u64,
        ty: u8,
        icb: i32,
        result: *mut Prepared,
    ) -> i32;
}

const MASK_SLOTS: u32 = 65_536;
const MASK_STRIDE: u64 = 48;

fn add(p: *mut u64, amount: u32) {
    unsafe { *p = (*p).wrapping_add(amount.into()) }
}

impl MultiApi {
    fn clear_chains(&self) {
        unsafe {
            *self.next = ptr::null();
            *self.next_mesh = ptr::null();
        }
    }

    fn range(&self, range: Masked, words: u32) {
        unsafe {
            *self.out = range.out;
            *self.gpu = range.gpu;
            *self.bytes = range.bytes;
            *self.words = words;
        }
    }

    fn masked(&self, n: u32) {
        add(self.masked_calls, 1);
        add(self.masked, n);
    }
}

enum Record {
    Array(Draw),
    Elements(Indexed),
}

impl Record {
    fn pointers(&self) -> (*const Draw, *const Indexed) {
        match self {
            Self::Array(d) => (d, ptr::null()),
            Self::Elements(d) => (ptr::null(), d),
        }
    }

    fn draw(&mut self, m: &Multi, i: u32, counter: u64) {
        let address = m.address(i);
        match self {
            Self::Array(d) => {
                d.index = i as i32;
                d.indirect = address;
                d.counter = counter;
            }
            Self::Elements(d) => {
                d.index = i as i32;
                d.indirect = address;
                d.counter = counter;
            }
        }
        let (dw, di) = self.pointers();
        unsafe { (feo_multi_api.draw)(dw, di) };
    }
}

impl Multi {
    fn record(&self) -> Record {
        if self.ty < 0 {
            Record::Array(Draw {
                prim: self.prim,
                first: 0,
                count: 0,
                instances: 1,
                base_instance: 0,
                indirect: self.indirect,
                counter: self.counter,
                index: 0,
                pad: MaybeUninit::new(0),
            })
        } else {
            Record::Elements(Indexed {
                prim: self.prim,
                ty: self.ty,
                count: 0,
                base: 0,
                base_instance: 0,
                instances: 1,
                buffer: self.buffer,
                indirect: self.indirect,
                counter: self.counter,
                index: 0,
                pad: MaybeUninit::new(0),
            })
        }
    }

    fn address(&self, i: u32) -> u64 {
        self.indirect
            .wrapping_add((i as u64).wrapping_mul(self.stride as u64))
    }

    fn land(&self) {
        unsafe {
            (feo_multi_api.updates)();
            if *feo_multi_api.has_clears == 0 {
                return;
            }
            if let Some(end) = self.counter.checked_add(4) {
                feo_lc_range(self.counter, end);
            } else {
                feo_lc_storage_all();
            }
            if self.indirect != 0 {
                let mut lo = 0;
                let mut span = 0;
                let width = if self.ty < 0 { 16 } else { 20 };
                if mdx_multi_span(
                    self.indirect,
                    self.stride,
                    self.max as u32,
                    width,
                    &mut lo,
                    &mut span,
                ) != 0
                {
                    feo_lc_range(lo, lo + span);
                } else {
                    feo_lc_storage_all();
                }
            }
        }
    }

    fn prepare(&self, words: u32, extra: u32, icb: bool) -> Prepared {
        let mut p = Prepared::default();
        let indexed = self.ty >= 1 && (icb || unsafe { (feo_multi_api.sparse)(self.buffer) } != 0);
        let (buffer, ty) = if indexed {
            (self.buffer, self.ty as u8)
        } else {
            (0, 0)
        };
        let find = |p: &mut Prepared| unsafe {
            feo_multi_find(self, words, buffer, ty, i32::from(icb), p)
        };
        if find(&mut p) == 0 {
            let gpu = unsafe { (feo_multi_api.run)(self, extra, i32::from(icb)) };
            if gpu != 0 {
                if !icb {
                    p.range.out = gpu;
                }
                find(&mut p);
            }
        }
        p
    }

    fn try_icb(&self, record: &mut Record, words: u32) -> bool {
        if unsafe { feo_multi_icb_ok(self, words) } == 0 {
            return false;
        }
        let prepared = self.prepare(words, 0, true);
        if prepared.commands.is_null() || prepared.command_range == 0 {
            return false;
        }
        let api = unsafe { &feo_multi_api };
        api.clear_chains();
        unsafe {
            feo_multi_icb(prepared.commands, prepared.command_range);
            *api.reject = 0;
            record.draw(self, 0, self.counter);
            feo_multi_icb(ptr::null_mut(), 0);
            if *api.reject != 0 {
                *api.reject = 0;
                return false;
            }
        }
        let n = self.max as u32;
        api.masked(n);
        add(api.icb_calls, 1);
        add(api.icb_max, n);
        true
    }

    fn continue_chain(&self, out: u64, n: u32) -> bool {
        if n < 2 {
            return false;
        }
        let mut c = Chain::default();
        match unsafe { feo_multi_chain(self.counter, &mut c) } {
            1 => {
                let issue = unsafe { &feo_draw_api };
                if self.ty < 0 {
                    for i in 1..n {
                        let args = out.wrapping_add(MASK_STRIDE * i as u64);
                        unsafe { (issue.indirect)(c.encoder, c.primitive, args) };
                    }
                } else {
                    for i in 1..n {
                        let args = out.wrapping_add(MASK_STRIDE * i as u64);
                        unsafe {
                            (issue.indexed_indirect)(
                                c.encoder,
                                c.primitive,
                                c.ty,
                                c.gpu,
                                c.bytes as usize,
                                args,
                            )
                        };
                    }
                }
                let api = unsafe { &feo_multi_api };
                add(api.draws, n - 1);
                unsafe { *api.pass_bar = *api.barrier };
                add(api.fast, n - 1);
            }
            2 => unsafe { (feo_multi_api.mesh)(out, n) },
            _ => return false,
        }
        true
    }

    fn masked(&self, record: &mut Record, range: Masked, words: u32) {
        let api = unsafe { &feo_multi_api };
        let n = self.max as u32;
        api.masked(n);
        api.clear_chains();
        unsafe { *api.current = self };
        api.range(range, words);
        record.draw(self, 0, self.counter);
        api.range(Masked::default(), 0);
        if !self.continue_chain(range.out, n) {
            for i in 1..n {
                let out = range.out.wrapping_add(MASK_STRIDE * i as u64);
                api.range(Masked { out, ..range }, words);
                record.draw(self, i, self.counter);
            }
            api.range(Masked::default(), 0);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_draw_multi(m: &Multi) {
    if m.counter == 0 || m.max <= 0 {
        return;
    }
    m.land();
    let api = unsafe { &feo_multi_api };
    let mut record = m.record();
    let (dw, di) = record.pointers();
    let extra = unsafe { feo_multi_extra(dw, di) };
    let big = m.ty >= 0 && unsafe { feo_ix_big(m.buffer) } != 0;
    let n = m.max as u32;
    let mut masked = false;
    if !big && n <= MASK_SLOTS && unsafe { (api.wanted)(dw, di) } != 0 {
        let words = if m.ty < 0 { 4 } else { 5 };
        if extra == 0 && m.try_icb(&mut record, words) {
            return;
        }
        let range = m.prepare(words | extra, extra, false).range;
        if range.out != 0 {
            m.masked(&mut record, range, words | extra);
            masked = true;
        }
    }
    if !masked {
        // Bound the CPU loop by the resolved count, even for INT_MAX.
        let count = n.min(unsafe { (api.count)(m.counter) });
        add(api.counted_calls, 1);
        add(api.counted, count);
        for i in 0..count {
            record.draw(m, i, 0);
        }
    }
    unsafe { *api.current = ptr::null() };
    api.clear_chains();
}

const _: () = {
    assert!(size_of::<Multi>() == 48 && offset_of!(Multi, ty) == 40);
    assert!(size_of::<Prepared>() == 40 && size_of::<Chain>() == 40);
    assert!(size_of::<MultiApi>() == 26 * 8);
};

// Physical targets with at least one writable channel. The common path
// compresses eight four-bit masks without walking individual attachments.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_draw_colors(
    mut channels: u32,
    outputs: u32,
    mapping: *const [u8; 8],
) -> u32 {
    if let Some(map) = unsafe { mapping.as_ref() } {
        let mut result = 0;
        for (physical, &logical) in map.iter().enumerate() {
            if logical < 8 && channels >> (4 * logical) & 15 != 0 && outputs >> logical & 1 != 0 {
                result |= 1 << physical;
            }
        }
        return result;
    }
    channels = (channels | channels >> 1) & 0x5555_5555;
    channels = (channels | channels >> 2) & 0x1111_1111;
    channels = (channels | channels >> 3) & 0x0303_0303;
    channels = (channels | channels >> 6) & 0x000f_000f;
    (channels | channels >> 12) & 0xff & outputs
}

type Shader = *mut c_void;

#[repr(C)]
struct Binding {
    kind: u8,
    write: u8,
    types: [MaybeUninit<u8>; 2],
    reg: u16,
    tail: [MaybeUninit<u8>; 22],
}

const TEXTURE: u8 = 3;
const IMAGE: u8 = 4;
const TEX_BUFFER: u8 = 5;
const STORAGE: u8 = 6;
const TEX_UBO: u8 = 13;
const STORAGE_UBO: u8 = 16;
const DYNAMIC: u8 = 17;
const SEPARATE: u8 = 19;
const TEX_POOL: u8 = 22;
const HANDLE: u8 = 24;
const GLOBAL: u8 = 28;
const IMAGE_UBO: u8 = 30;
const BUFFER_UBO: u8 = 31;
const STORAGE_PUSH: u8 = 33;
const IMAGE_POOL: u8 = 43;
const IMAGE_PUSH: u8 = 45;

const WRITES_IMAGE: u8 = 1;
const WRITES_STORAGE: u8 = 2;
const WRITES_GLOBAL: u8 = 4;
const UNNAMED: u8 = 8;
const TEXTURE_SLOTS: u8 = 16;
const COMPUTED: u8 = 128;

fn shader_flags(bindings: &[Binding], read_only: u32) -> u8 {
    let mut flags = COMPUTED;
    for b in bindings {
        if b.write != 0 {
            flags |= match b.kind {
                IMAGE | IMAGE_UBO | IMAGE_PUSH | IMAGE_POOL => WRITES_IMAGE,
                STORAGE if b.reg < 32 && read_only >> b.reg & 1 != 0 => 0,
                STORAGE | STORAGE_UBO | STORAGE_PUSH => WRITES_STORAGE,
                GLOBAL => WRITES_GLOBAL,
                _ => 0,
            };
        }
        flags |= match b.kind {
            TEXTURE if b.reg < 256 => TEXTURE_SLOTS,
            TEX_UBO | DYNAMIC | SEPARATE | TEX_POOL | HANDLE | IMAGE | IMAGE_UBO | IMAGE_PUSH
            | IMAGE_POOL | TEX_BUFFER | BUFFER_UBO | GLOBAL => UNNAMED,
            _ => 0,
        };
    }
    flags
}

#[repr(C)]
struct Reflection {
    bindings: *const Binding,
    cached: *mut u8,
    count: i32,
    stage: i32,
    read_only: u32,
}

impl Reflection {
    fn bindings(&self) -> &[Binding] {
        if self.count <= 0 {
            return &[];
        }
        unsafe { slice::from_raw_parts(self.bindings, self.count as usize) }
    }

    fn flags(&self) -> u8 {
        unsafe {
            if *self.cached == 0 {
                *self.cached = shader_flags(self.bindings(), self.read_only);
            }
            *self.cached
        }
    }

    fn textures(&self, stage: i32) -> impl Iterator<Item = i32> + '_ {
        self.bindings()
            .iter()
            .filter(|b| b.kind == TEXTURE && b.reg < 256)
            .map(move |b| unsafe { feo_draw_tid(stage, i32::from(b.reg)) })
            .filter(|tid| *tid >= 0)
    }
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Access {
    writes: u8,
    unnamed: u8,
    slots: u16,
}

impl Access {
    fn add(&mut self, slot: usize, flags: u8) {
        self.writes |= flags & 7;
        if flags & UNNAMED != 0 {
            self.unnamed |= if slot == 1 { 2 } else { 1 };
        }
        if flags & TEXTURE_SLOTS != 0 {
            self.slots |= 1 << slot;
        }
    }

    fn include(&mut self, slot: usize, shader: Shader) {
        if !shader.is_null() {
            self.add(slot, unsafe { feo_draw_reflect(shader) }.flags());
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_draw_access(program: &[Shader; 6]) -> Access {
    let mut access = Access::default();
    for (slot, &shader) in program.iter().enumerate() {
        access.include(slot, shader);
    }
    access
}

#[repr(C)]
struct Stages {
    program: *const [Shader; 6],
    extra: [Shader; 3],
}

impl Stages {
    fn get(&self, slot: usize) -> Shader {
        if slot < 6 {
            unsafe { (*self.program)[slot] }
        } else {
            self.extra[slot - 6]
        }
    }

    // Bits 6–8 represent native task, mesh and lean geometry shaders. A
    // tessellated raster shader at index zero reads domain-stage slots.
    fn active(
        &self,
        mask: u16,
        deduplicate: bool,
    ) -> impl Iterator<Item = (Shader, Reflection, i32)> + '_ {
        let mut bits = mask & 0x1df;
        core::iter::from_fn(move || {
            while bits != 0 {
                let slot = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let shader = self.get(slot);
                let stage = [0, 1, 2, 3, 4, 5, 3, 4, 2][slot];
                if shader.is_null() || (deduplicate && slot >= 6 && shader == self.get(stage)) {
                    continue;
                }
                let reflection = unsafe { feo_draw_reflect(shader) };
                let bound = if slot == 0 && reflection.stage == 4 {
                    4
                } else {
                    stage as i32
                };
                return Some((shader, reflection, bound));
            }
            None
        })
    }
}

#[repr(C)]
struct Seen {
    pass: *mut u64,
    ids: *mut u32,
    count: *mut i32,
}

impl Seen {
    fn hazard(&self, pass: u64, reflection: &Reflection, stage: i32, primitive: bool) -> i32 {
        if unsafe { *self.pass } != pass {
            unsafe {
                *self.pass = pass;
                *self.count = 0;
            }
        }
        for tid in reflection.textures(stage) {
            let n = unsafe { *self.count } as usize;
            if unsafe { slice::from_raw_parts(self.ids, n) }.contains(&(tid as u32)) {
                continue;
            }
            // The host takes a strong view while holding the registry lock.
            // Never cache a missed lookup, since the slot can resolve later.
            let reason = unsafe { feo_draw_check(tid, i32::from(primitive), i32::from(n == 256)) };
            if reason < 0 {
                continue;
            }
            if n < 256 && (!primitive || reason == 0) {
                unsafe {
                    self.ids.add(n).write(tid as u32);
                    *self.count += 1;
                }
            }
            if reason != 0 {
                return reason;
            }
        }
        0
    }
}

#[repr(C)]
struct Hazards {
    alias_seen: Seen,
    primitive_seen: Seen,
    pass: *const u64,
    owners: *const i32,
    all: *mut i32,
    writes: [*mut u64; 3],
    prior: *const i32,
    prior_all: *const i32,
    pending: *mut i32,
    wrote: *mut i32,
    relaxed: *const i32,
    flushed: *const i32,
}

unsafe extern "C" {
    static feo_draw_hazards: Hazards;
}

unsafe extern "C-unwind" {
    fn feo_draw_reflect(shader: Shader) -> Reflection;
    fn feo_draw_tid(stage: i32, reg: i32) -> i32;
    fn feo_draw_check(tid: i32, primitive: i32, full: i32) -> i32;
    fn feo_draw_flush(why: i32, shader: Shader);
    fn feo_draw_primitive_barrier(hit: i32);
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_draw_before(
    stages: &Stages,
    mut access: Access,
    encoding: i32,
    discard: i32,
    feedback: i32,
) {
    let h = unsafe { &feo_draw_hazards };
    for (i, &shader) in stages.extra.iter().enumerate() {
        access.include(6 + i, shader);
    }
    if access.writes != 0 {
        unsafe { *h.all = 1 };
        for (i, &counter) in h.writes.iter().enumerate() {
            if access.writes >> i & 1 != 0 {
                add(counter, 1);
            }
        }
    }
    let relaxed = encoding != 0 && unsafe { *h.relaxed != 0 };
    let pass = unsafe { *h.pass };
    if relaxed && unsafe { *h.flushed == 0 && (*h.owners != 0 || *h.all != 0) } {
        let raster = discard == 0;
        if unsafe { *h.all } != 0 || access.unnamed & (if raster { 3 } else { 1 }) != 0 {
            unsafe { feo_draw_flush(2, stages.get(usize::from(raster))) };
        } else {
            let slots = if raster {
                access.slots
            } else {
                access.slots & !2
            };
            for (shader, reflection, stage) in stages.active(slots, true) {
                let why = h.alias_seen.hazard(pass, &reflection, stage, false);
                if why != 0 {
                    unsafe { feo_draw_flush(why, shader) };
                    break;
                }
            }
        }
    }
    let pre_fragment = access.slots & !2;
    let mut hit = false;
    if relaxed
        && pre_fragment != 0
        && unsafe { *h.pending == 0 && (*h.prior != 0 || *h.prior_all != 0) }
    {
        hit = unsafe { *h.prior_all } != 0
            || stages
                .active(pre_fragment, true)
                .any(|(_, reflection, stage)| {
                    h.primitive_seen.hazard(pass, &reflection, stage, true) != 0
                });
    }
    if encoding != 0
        && (hit || unsafe { *h.pending != 0 })
        && (access.writes != 0 || feedback != 0 || access.unnamed & 1 != 0 || pre_fragment != 0)
    {
        unsafe { feo_draw_primitive_barrier(i32::from(hit)) };
    }
    // A flush clears the alias set. The draw's own writes still follow it.
    if access.writes != 0 {
        unsafe { *h.all = 1 };
    }
    if access.writes != 0 || feedback != 0 {
        unsafe { *h.wrote = 1 };
    }
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Attachment {
    texture: *const c_void,
    serial: u64,
    location: u64,
}

unsafe extern "C-unwind" {
    fn feo_draw_attachment(slot: i32) -> Attachment;
    fn feo_draw_location(tid: i32, location: *mut u64) -> u64;
    fn feo_draw_alias(tid: i32, texture: *const c_void, root: *mut *const c_void) -> i32;
    fn feo_draw_view(slot: i32, tid: i32) -> i32;
    fn feo_draw_split(shader: Shader, stage: i32, serial: u64);
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_draw_feedback(
    stages: &Stages,
    slots: u16,
    color: u32,
    depth: u32,
    count: i32,
) {
    // Query only written attachments. Prefer the depth target, then test
    // colours in ascending slot order. Cache Metal roots for one stage.
    let mut targets = [(0, Attachment::default()); 9];
    let mut n = 0;
    for k in core::iter::once(8).chain(0..count.min(8)) {
        if (if k == 8 { depth } else { color >> k & 1 }) == 0 {
            continue;
        }
        let target = unsafe { feo_draw_attachment(k) };
        if !target.texture.is_null() {
            targets[n] = (k, target);
            n += 1;
        }
    }
    if n == 0 {
        return;
    }
    for (shader, reflection, stage) in stages.active((slots & 0x1d) | 0x1c0, false) {
        let mut roots = [ptr::null(); 9];
        for tid in reflection.textures(stage) {
            let mut location = 0;
            let serial = unsafe { feo_draw_location(tid, &mut location) };
            if serial == 0 {
                continue;
            }
            for ((slot, target), root) in targets[..n].iter().zip(&mut roots) {
                if (target.serial == serial
                    || (location != 0
                        && target.location == location
                        && unsafe { feo_draw_alias(tid, target.texture, root) } != 0))
                    && unsafe { feo_draw_view(*slot, tid) } != 0
                {
                    unsafe { feo_draw_split(shader, stage, serial) };
                    return;
                }
            }
        }
    }
}

const _: () = {
    assert!(size_of::<Binding>() == 28 && offset_of!(Binding, reg) == 4);
    assert!(size_of::<Reflection>() == 32 && size_of::<Access>() == 4);
    assert!(size_of::<Stages>() == 32 && size_of::<Hazards>() == 18 * 8);
    assert!(size_of::<Attachment>() == 24);
};

// A pass may reopen after an earlier scan queued dispatches. Repeated
// CALLs can share a command address. Consume exactly one matching prior
// entry per encounter, never a dispatch added by this scan.
#[repr(C)]
struct Cursor {
    next: *const u8,
    returns: [*const u8; 8],
    depth: i32,
    index: i32,
    bad: i32,
    multi: i32,
}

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
struct Span {
    lo: u64,
    hi: u64,
}

#[repr(C)]
struct Hoist {
    ops: *mut *const u8,
    count: *mut i32,
    moved: *mut u64,
    depth: *mut u64,
    stops: *mut [u64; 8],
    reads: *mut Span,
    writes: *mut Span,
    barrier: *mut i32,
    allowed: u32,
    state: unsafe extern "C-unwind" fn(u32, *const u8) -> i32,
    dispatch: unsafe extern "C-unwind" fn(*const u8),
}

unsafe extern "C" {
    static feo_draw_scan: Hoist;
    fn feo_op_next(cursor: *mut Cursor, handles: *const u64, n: i32) -> Command;
    fn csh_hit(writes: *const Span, nw: i32, reads: *const Span, nr: i32) -> i32;
}

unsafe extern "C-unwind" {
    fn feo_draw_reads(op: u32, bytes: u32, data: *const u8, count: *mut i32) -> i32;
    fn feo_draw_writes(data: *const u8, count: *mut i32, depth: *mut i32) -> Shader;
    fn feo_draw_conflict(shader: Shader) -> i32;
    fn feo_draw_moving(shader: Shader, depth: i32);
}

fn already_ran(records: &[*const u8], ran: &mut u64, record: *const u8) -> bool {
    for (i, &p) in records.iter().enumerate() {
        if *ran >> i & 1 == 0 && p == record {
            *ran |= 1 << i;
            return true;
        }
    }
    false
}

impl Hoist {
    fn stop(&self, index: usize) {
        unsafe { add(&raw mut (*self.stops)[index], 1) };
    }
}

// State changes seen by this scan are temporary. The caller snapshots
// replay state only once the cheap opcode filter finds a dispatch. A move
// is safe only when it cannot observe a depth/stencil write or overwrite
// an earlier read, and does not force a deferred clear ahead of the draw.
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_draw_hoist(
    cursor: &mut Cursor,
    handles: *const u64,
    n: i32,
    mut nr: i32,
    depth_written: i32,
) -> i32 {
    let h = unsafe { &feo_draw_scan };
    let mut barrier = false;
    let mut wrote = depth_written != 0;
    let mut ran = 0;
    let mut moved = 0;
    let prior = unsafe { slice::from_raw_parts(h.ops, *h.count as usize) };
    for _ in 0..4096 {
        let cmd = unsafe { feo_op_next(cursor, handles, n) };
        if cmd.address.is_null() {
            break;
        }
        let data = cmd.address.wrapping_add(8);
        match cmd.header.op {
            28 => {
                let bits = unsafe { data.cast::<u32>().read_unaligned() };
                if bits & !h.allowed != 0 {
                    h.stop(5);
                    break;
                }
                barrier |= bits != 0;
            }
            25 | 26 => {
                match unsafe { feo_draw_reads(cmd.header.op, cmd.header.size, data, &mut nr) } {
                    -1 => {
                        h.stop(1);
                        break;
                    }
                    0 => (),
                    _ => wrote = true,
                }
            }
            27 => {
                if already_ran(prior, &mut ran, cmd.address) {
                    continue;
                }
                let (mut nw, mut depth) = (0, 0);
                let shader = unsafe { feo_draw_writes(data, &mut nw, &mut depth) };
                let count = unsafe { *h.count };
                let reason = if shader.is_null() {
                    2
                } else if depth != 0 && wrote {
                    7
                } else if unsafe { csh_hit(h.writes, nw, h.reads, nr) } != 0 {
                    3
                } else if unsafe { feo_draw_conflict(shader) } != 0 {
                    5
                } else if count >= 64 {
                    4
                } else {
                    0
                };
                if reason != 0 {
                    h.stop(reason);
                    break;
                }
                unsafe {
                    feo_draw_moving(shader, depth);
                    if barrier {
                        *h.barrier = 1;
                        barrier = false;
                    }
                    (h.dispatch)(data);
                    // Dispatch can update the live count. Append to its
                    // current end, preserving the prior prefix.
                    h.ops.add(*h.count as usize).write(cmd.address);
                    *h.count += 1;
                    add(h.moved, 1);
                    add(h.depth, depth as u32);
                }
                moved += 1;
            }
            // Transform feedback saves and restores GPU counters.
            _ if cmd.header.op == 44 || unsafe { (h.state)(cmd.header.op, data) } == 0 => {
                h.stop(5);
                break;
            }
            _ => (),
        }
    }
    if cursor.bad != 0 {
        h.stop(6);
    }
    moved
}

const _: () = {
    assert!(size_of::<Cursor>() == 88 && size_of::<Command>() == 16);
    assert!(size_of::<Span>() == 16 && size_of::<Hoist>() == 88);
};

const STENCIL: u32 = 1;
const VIEWPORT: u32 = 2;
const SCISSOR: u32 = 4;
const CULL: u32 = 8;
const WIND: u32 = 16;
const FILL: u32 = 32;
const BIAS: u32 = 64;
const CLIP: u32 = 128;
const BLEND: u32 = 256;
const BOUNDS: u32 = 512;

#[derive(Copy, Clone, PartialEq, Default)]
#[repr(C)]
struct Viewport {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    near: f64,
    far: f64,
}

impl Viewport {
    fn flip(&mut self) {
        self.y += self.height;
        self.height = -self.height;
    }
}

#[repr(C)]
#[derive(Copy, Clone, PartialEq, Debug, Default)]
struct Rect {
    x: usize,
    y: usize,
    width: usize,
    height: usize,
}

impl Rect {
    fn clipped(self, [x, y, w, h]: [i32; 4]) -> Option<Self> {
        let x1 = (i64::from(x) + i64::from(w)).min(self.width as i64);
        let y1 = (i64::from(y) + i64::from(h)).min(self.height as i64);
        let x0 = i64::from(x.max(0));
        let y0 = i64::from(y.max(0));
        (x1 > x0 && y1 > y0).then(|| Self {
            x: x0 as usize,
            y: y0 as usize,
            width: (x1 - x0) as usize,
            height: (y1 - y0) as usize,
        })
    }
}

#[derive(Default)]
#[repr(C)]
struct Dynamic {
    ok: u32,
    refs: [u32; 2],
    viewport: Viewport,
    scissor: Rect,
    cull: i32,
    wind: i32,
    fill: i32,
    clip: i32,
    far: i32,
    origin: i32,
    queue_origin: i32,
    clamp: u8,
    bias: [f32; 3],
    blend: [f32; 4],
    bounds: [f32; 2],
}

#[repr(C)]
struct Raster {
    width: usize,
    height: usize,
    area_width: usize,
    area_height: usize,
    need: u32,
    origin: i32,
    queue_origin: i32,
    far: i32,
    clamp: u8,
    wide: u8,
    discard: u8,
    depth_clamp: u8,
    cull: u8,
    front: u8,
    mode: u8,
    offset: u8,
}

#[repr(C)]
struct DynamicApi {
    refs: *const [u32; 2],
    viewport: *const [f32; 4],
    depth: *const [f32; 2],
    swizzle: *const [u8; 4],
    has_viewport: *const i32,
    scissor: *const [i32; 4],
    has_scissor: *const i32,
    bias: *const [f32; 3],
    blend: *const [f32; 4],
    stencil: unsafe extern "C-unwind" fn(Encoder, u32, u32),
    set_viewport: unsafe extern "C-unwind" fn(Encoder, Viewport),
    set_scissor: unsafe extern "C-unwind" fn(Encoder, Rect),
    cull: unsafe extern "C-unwind" fn(Encoder, usize),
    wind: unsafe extern "C-unwind" fn(Encoder, usize),
    fill: unsafe extern "C-unwind" fn(Encoder, usize),
    set_bias: unsafe extern "C-unwind" fn(Encoder, f32, f32, f32),
    clip: unsafe extern "C-unwind" fn(Encoder, bool),
    set_blend: unsafe extern "C-unwind" fn(Encoder, f32, f32, f32, f32),
    bounds: unsafe extern "C-unwind" fn(Encoder) -> i32,
    swizzle_error: unsafe extern "C-unwind" fn(),
}

impl Raster {
    fn viewport(&self, api: &DynamicApi) -> Viewport {
        let mut v = if unsafe { *api.has_viewport } != 0 {
            let [x, y, width, height] = unsafe { (*api.viewport).map(f64::from) };
            let [near, far] = unsafe { (*api.depth).map(f64::from) };
            Viewport {
                x,
                y,
                width,
                height,
                near,
                far,
            }
        } else {
            Viewport {
                width: self.width as f64,
                height: self.height as f64,
                far: 1.,
                ..Viewport::default()
            }
        };
        if self.origin != 0 {
            v.flip();
        }
        match u32::from_le_bytes(unsafe { *api.swizzle }) {
            0 => (),
            0x100 => v.flip(),
            _ => unsafe { (api.swizzle_error)() },
        }
        v
    }

    fn scissor(&self, api: &DynamicApi) -> Option<Rect> {
        let rect = Rect {
            width: if self.area_width == 0 {
                self.width
            } else {
                self.area_width
            },
            height: if self.area_height == 0 {
                self.height
            } else {
                self.area_height
            },
            ..Rect::default()
        };
        if self.discard != 0 || unsafe { *api.has_scissor } == 0 {
            Some(rect)
        } else {
            rect.clipped(unsafe { *api.scissor })
        }
    }

    fn bias(&self, api: &DynamicApi) -> ([f32; 3], i32) {
        if self.clamp != 0 {
            return ([0.; 3], 0);
        }
        let clip = i32::from(self.depth_clamp == 0);
        if self.offset & (if self.wide != 0 { 2 } else { 4 }) != 0 {
            let [factor, units, clamp] = unsafe { *api.bias };
            return ([units, factor, clamp], clip);
        }
        // A z=w triangle can land a depth ULP short on Apple rasterizers.
        // Clamp a small positive bias only for increasing depth ranges.
        if self.far != 0
            && self.wide == 0
            && unsafe { *api.has_viewport == 0 || (*api.depth)[1] > (*api.depth)[0] }
        {
            return ([16., 0., 0.], 0);
        }
        ([0.; 3], clip)
    }
}

// Stencil, viewport and scissor changes precede any early return. The
// depth-bounds helper mutates the shared cache itself, so no Rust borrow
// of that cache spans the callback.
#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_draw_dynamic(
    en: Encoder,
    raster: &Raster,
    cache: *mut Dynamic,
    api: &DynamicApi,
) -> i32 {
    let need = raster.need;
    let state = unsafe { &mut *cache };
    if need & STENCIL != 0 {
        let refs = unsafe { *api.refs };
        if state.ok & STENCIL == 0 || state.refs != refs {
            unsafe { (api.stencil)(en, refs[0], refs[1]) };
            state.refs = refs;
            state.ok |= STENCIL;
        }
    }
    if need & VIEWPORT != 0 {
        let v = raster.viewport(api);
        if state.ok & VIEWPORT == 0 || state.viewport != v {
            unsafe { (api.set_viewport)(en, v) };
            state.viewport = v;
            state.ok |= VIEWPORT;
        }
        state.origin = raster.origin;
    }
    if need & SCISSOR != 0 {
        let Some(scissor) = raster.scissor(api) else {
            return 1;
        };
        if state.ok & SCISSOR == 0 || state.scissor != scissor {
            unsafe { (api.set_scissor)(en, scissor) };
            state.scissor = scissor;
            state.ok |= SCISSOR;
        }
    }
    if need & CULL != 0 && raster.cull == 3 && raster.discard == 0 && raster.wide == 0 {
        return 2;
    }
    if need & BOUNDS != 0 && unsafe { (api.bounds)(en) } == 0 {
        return 3;
    }
    let state = unsafe { &mut *cache };
    if need & (CULL | WIND | FILL | BIAS | CLIP) != 0 {
        let cull = if raster.wide == 0 && raster.cull < 3 {
            i32::from(raster.cull)
        } else {
            0
        };
        let wind = i32::from(i32::from(raster.front == 1) != raster.queue_origin);
        let fill = i32::from(raster.mode == 1 && raster.wide == 0);
        let (bias, clip) = raster.bias(api);
        if state.ok & CULL == 0 || state.cull != cull {
            unsafe { (api.cull)(en, cull as usize) };
            state.cull = cull;
            state.ok |= CULL;
        }
        if state.ok & WIND == 0 || state.wind != wind {
            unsafe { (api.wind)(en, wind as usize) };
            state.wind = wind;
            state.ok |= WIND;
        }
        if state.ok & FILL == 0 || state.fill != fill {
            unsafe { (api.fill)(en, fill as usize) };
            state.fill = fill;
            state.ok |= FILL;
        }
        if state.ok & BIAS == 0 || state.bias != bias {
            unsafe { (api.set_bias)(en, bias[0], bias[1], bias[2]) };
            state.bias = bias;
            state.ok |= BIAS;
        }
        if state.ok & CLIP == 0 || state.clip != clip {
            unsafe { (api.clip)(en, clip != 0) };
            state.clip = clip;
            state.ok |= CLIP;
        }
        state.far = raster.far;
        state.clamp = raster.clamp;
        state.queue_origin = raster.queue_origin;
    }
    if need & BLEND != 0 {
        let b = unsafe { *api.blend };
        if state.ok & BLEND == 0 || state.blend != b {
            unsafe { (api.set_blend)(en, b[0], b[1], b[2], b[3]) };
            state.blend = b;
            state.ok |= BLEND;
        }
    }
    0
}

const _: () = {
    assert!(size_of::<Dynamic>() == 168 && offset_of!(Dynamic, bias) == 128);
    assert!(size_of::<Raster>() == 56 && size_of::<DynamicApi>() == 20 * 8);
};

// Early draw routing runs before opening a render pass. The driver can
// re-enter replay from the wide-line, mesh, geometry and tessellation paths.
// Read the live flags again after these calls. Never borrow mutable globals
// across a call, or retain a shader beyond the bound program's lifetime.
type Program = *mut c_void;
type DrawCheck = unsafe extern "C-unwind" fn(Program, *const Draw, *const Indexed) -> i32;
type ProgramDraw = unsafe extern "C-unwind" fn(Program, *const Draw, *const Indexed);
type Action = unsafe extern "C-unwind" fn();

#[repr(C)]
struct Begin {
    encoder: *const Encoder,
    geometry: *const Program,
    icb: *const Encoder,
    bound: *const *const c_void,
    wide: *const i32,
    pv_mesh: *const i32,
    geo_mesh: *const i32,
    mesh: *const i32,
    omit: *const i32,
    no_color: *const i32,
    faces: *const i32,
    feedback: *const i32,
    discard: *const i32,
    updates: *const i32,
    mirrors: *const i32,
    dump: *const i32,
    pending: *mut i32,
    base: *mut u32,
    conflicts: *mut u64,
    landed: *const u64,
    next: *const *const u8,
    restart: *const Restart,
    span: unsafe extern "C-unwind" fn(u64, u64, u32),
    args: unsafe extern "C-unwind" fn(*mut Draw, *mut Indexed, *mut i32, *const c_char) -> i32,
    resolve: unsafe extern "C-unwind" fn(*const Indexed, *mut Indexed) -> i32,
    program: unsafe extern "C-unwind" fn(*const c_void) -> Program,
    wants_line: DrawCheck,
    line: DrawCheck,
    wants_mesh: DrawCheck,
    pv: DrawCheck,
    live: unsafe extern "C-unwind" fn(u64, i32) -> i32,
    alias: unsafe extern "C-unwind" fn(Program, u32),
    image: unsafe extern "C-unwind" fn(Program, u32),
    tessellate: ProgramDraw,
    geometry_draw: unsafe extern "C-unwind" fn(Program, *const Draw, *const Indexed, u32),
    mesh_flush: Action,
    end: Action,
    split: Action,
    next_masked: unsafe extern "C-unwind" fn(*const Draw, *const Indexed) -> i32,
    check_geometry: unsafe extern "C-unwind" fn(Program),
    capture: ProgramDraw,
    lazy: unsafe extern "C-unwind" fn() -> i32,
    update_conflicts: DrawCheck,
    mirror_conflicts: DrawCheck,
    mirror_drain: Action,
    vertex_dump: unsafe extern "C-unwind" fn(Shader, *const Draw, *const Indexed),
    take: unsafe extern "C-unwind" fn(Program),
    resolve_clears: unsafe extern "C-unwind" fn(Program),
    convert: unsafe extern "C-unwind" fn(*const Draw, *const Indexed),
    find: unsafe extern "C-unwind" fn(
        u64,
        u64,
        u32,
        i32,
        u64,
        u8,
        *mut u64,
        *mut u64,
        *mut u64,
    ) -> i32,
    mask: unsafe extern "C-unwind" fn(*const Draw, *const Indexed) -> u64,
    prescan: Action,
    widen: unsafe extern "C-unwind" fn(*const Indexed),
}

#[repr(C)]
struct Features {
    vertex: Shader,
    patch: u8,
    geometry: u8,
    check: u8,
    feedback: u8,
    discard: u8,
    image: u8,
}

unsafe extern "C" {
    static feo_draw_begin_api: Begin;
}

unsafe extern "C-unwind" {
    fn feo_draw_features(program: Program) -> Features;
    fn feo_draw_large(program: Program, indexed: *const Indexed);
    fn feo_draw_skip(code: i32, arg: i32, program: Program);
    fn feo_draw_render(dw: *const Draw, di: *const Indexed, program: Program, range: Masked);
}

#[derive(Clone, Copy)]
struct Pair {
    array: *const Draw,
    indexed: *const Indexed,
}

impl Pair {
    fn fields(self) -> (i32, i32, u64, u64, i32) {
        if let Some(d) = unsafe { self.array.as_ref() } {
            (d.prim, d.count, d.indirect, d.counter, d.index)
        } else {
            let d = unsafe { &*self.indexed };
            (d.prim, d.count, d.indirect, d.counter, d.index)
        }
    }

    fn sparse(self) -> Option<(u64, u8)> {
        let d = unsafe { self.indexed.as_ref() }?;
        (d.ty >= 1 && unsafe { (feo_multi_api.sparse)(d.buffer) } != 0)
            .then_some((d.buffer, d.ty as u8))
    }

    fn live(self, api: &Begin) -> bool {
        let (_, _, _, counter, index) = self.fields();
        counter == 0 || unsafe { (api.live)(counter, index) } != 0
    }

    fn strip(
        self,
        api: &Begin,
        array: &mut MaybeUninit<Draw>,
        indexed: &mut MaybeUninit<Indexed>,
    ) -> Option<Self> {
        if let Some(d) = unsafe { self.indexed.as_ref() }
            && d.ty as u32 > 2
        {
            unsafe { feo_draw_skip(0, d.ty, ptr::null_mut()) };
            return None;
        }
        let (_, _, indirect, counter, _) = self.fields();
        let mut pair = self;
        if indirect != 0 {
            if counter != 0 {
                unsafe { (api.span)(counter, 4, 15) };
            }
            unsafe { (api.span)(indirect, if self.array.is_null() { 20 } else { 16 }, 15) };
            if !self.live(api) {
                return None;
            }
            let (dw, di) = if self.array.is_null() {
                unsafe { ptr::copy_nonoverlapping(self.indexed, indexed.as_mut_ptr(), 1) };
                (ptr::null_mut(), indexed.as_mut_ptr())
            } else {
                unsafe { ptr::copy_nonoverlapping(self.array, array.as_mut_ptr(), 1) };
                (array.as_mut_ptr(), ptr::null_mut())
            };
            let mut drained = 0;
            if unsafe { (api.args)(dw, di, &mut drained, c"quad strip".as_ptr()) } <= 0 {
                return None;
            }
            unsafe {
                *api.base = if dw.is_null() {
                    (*di).base_instance
                } else {
                    (*dw).base_instance
                } as u32
            };
            pair = Self {
                array: dw,
                indexed: di,
            };
        }
        let (_, n, _, _, _) = pair.fields();
        if n < 4 {
            return None;
        }
        if unsafe { trst_capacity(8, n as u32) } > u32::MAX as usize / 4 {
            unsafe { feo_draw_skip(1, n, ptr::null_mut()) };
            return None;
        }
        Some(pair)
    }

    fn route(self, api: &Begin, program: Program) -> bool {
        let Self {
            array: dw,
            indexed: di,
        } = self;
        if unsafe { *api.wide == 0 && (api.wants_line)(program, dw, di) != 0 }
            && (api.reject() || unsafe { (api.line)(program, dw, di) } != 0)
        {
            return true;
        }
        if unsafe { *api.pv_mesh == 0 && *api.wide == 0 && (api.wants_mesh)(program, dw, di) != 0 }
            && (api.reject() || unsafe { (api.pv)(program, dw, di) } != 0)
        {
            return true;
        }
        let features = unsafe { feo_draw_features(program) };
        let patch = self.fields().0 == 14 && features.patch != 0;
        if !patch && features.geometry == 0 {
            return false;
        }
        if !api.reject() && self.live(api) {
            unsafe {
                feo_draw_large(program, di);
                (api.alias)(program, 0x1f);
                (api.image)(program, if patch { 0x1f } else { 5 });
                if patch {
                    (api.tessellate)(program, dw, di);
                } else {
                    (api.geometry_draw)(program, dw, di, 0);
                }
            }
        }
        true
    }

    fn resources(self, api: &Begin, program: Program) -> bool {
        let Self {
            array: dw,
            indexed: di,
        } = self;
        if !api.encoding() {
            unsafe { *api.pending = 0 };
        }
        unsafe { (api.alias)(program, 0x1f) };
        let f = unsafe { feo_draw_features(program) };
        if f.image != 0 {
            unsafe { (api.image)(program, 0x1f) };
        }
        if f.check != 0 {
            unsafe { (api.check_geometry)(program) };
        }
        let discard = unsafe { *api.discard != 0 };
        let feedback = unsafe { *api.feedback != 0 };
        if (discard || feedback) && api.reject() {
            return false;
        }
        if unsafe { (*api.geometry).is_null() } && feedback && (discard || f.feedback != 0) {
            unsafe { (api.capture)(program, dw, di) };
            if discard {
                return false;
            }
        }
        if discard && f.discard == 0 {
            unsafe { feo_draw_skip(3, 0, program) };
            return false;
        }
        if !discard
            && f.vertex.is_null()
            && unsafe {
                *api.mesh == 0 && *api.geo_mesh == 0 && *api.pv_mesh == 0 && *api.wide == 0
            }
        {
            unsafe { feo_draw_skip(4, 0, program) };
            return false;
        }
        unsafe {
            if *api.updates != 0
                && (api.encoding() || (api.lazy)() != 0)
                && (api.update_conflicts)(program, dw, di) != 0
            {
                add(api.conflicts, 1);
                (api.end)();
                (feo_multi_api.updates)();
            }
            if *api.mirrors != 0 && (api.mirror_conflicts)(program, dw, di) != 0 {
                (api.mirror_drain)();
            }
            if *api.dump != 0 {
                (api.vertex_dump)(f.vertex, dw, di);
            }
            if *feo_multi_api.has_clears != 0 {
                let before = *api.landed;
                if api.encoding() {
                    (api.resolve_clears)(program);
                } else {
                    (api.take)(program);
                }
                if *api.landed != before {
                    (api.alias)(program, 0x1f);
                    if feo_draw_features(program).image != 0 {
                        (api.image)(program, 0x1f);
                    }
                }
            }
            if *api.pv_mesh == 0
                && ixc_wanted(dw.cast(), di.cast()) != 0
                && (feo_draw_api.converted)(dw, di).is_null()
            {
                (api.convert)(dw, di);
            }
        }
        true
    }

    fn mask(self, api: &Begin) -> Option<Masked> {
        let multi = unsafe { &feo_multi_api };
        let (_, _, indirect, counter, i) = self.fields();
        let words = if !self.array.is_null() {
            4
        } else if counter != 0 {
            5
        } else {
            13
        };
        let key = if counter != 0 { counter } else { indirect };
        let (buffer, ty) = self.sparse().unwrap_or((0, 0));
        let mut range = unsafe {
            Masked {
                out: *multi.out,
                gpu: *multi.gpu,
                bytes: *multi.bytes,
            }
        };
        if range.out == 0 {
            range = Masked::default();
            let find = |r: &mut Masked| unsafe {
                (api.find)(
                    indirect,
                    key,
                    words,
                    i,
                    buffer,
                    ty,
                    &mut r.out,
                    &mut r.gpu,
                    &mut r.bytes,
                )
            };
            if find(&mut range) == 0 {
                range.out = unsafe { (api.mask)(self.array, self.indexed) };
                if range.out != 0 {
                    find(&mut range);
                }
            }
        }
        (range.out != 0 || self.live(api)).then_some(range)
    }
}

impl Begin {
    fn encoding(&self) -> bool {
        unsafe { !(*self.encoder).is_null() }
    }
    fn icb(&self) -> bool {
        unsafe { !(*self.icb).is_null() }
    }
    fn reject(&self) -> bool {
        if !self.icb() {
            return false;
        }
        unsafe { *feo_multi_api.reject = 1 };
        true
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_draw_begin(array: *const Draw, indexed: *const Indexed) {
    let api = unsafe { &feo_draw_begin_api };
    let multi = unsafe { &feo_multi_api };
    let mut dw = MaybeUninit::uninit();
    let mut di = MaybeUninit::uninit();
    let mut pair = Pair { array, indexed };
    if unsafe { (*api.geometry).is_null() } && pair.fields().0 == 8 {
        let Some(strip) = pair.strip(api, &mut dw, &mut di) else {
            return;
        };
        pair = strip;
    }
    if unsafe { (*api.geometry).is_null() }
        && let Some(d) = unsafe { pair.indexed.as_ref() }
        && d.indirect != 0
        && unsafe { feo_ix_big(d.buffer) } != 0
    {
        let result = unsafe { (api.resolve)(pair.indexed, di.as_mut_ptr()) };
        if result == 0 {
            return;
        }
        if result > 0 {
            pair.indexed = di.as_ptr();
            unsafe { *api.base = (*pair.indexed).base_instance as u32 };
        }
    }
    let mut program = ptr::null_mut();
    if unsafe { (*api.geometry).is_null() && !(*api.bound).is_null() } {
        program = unsafe { (api.program)(*api.bound) };
        if pair.route(api, program) {
            return;
        }
    }
    unsafe {
        if *api.geo_mesh == 0 {
            (api.mesh_flush)();
        }
        if api.encoding() && *api.no_color != *api.omit {
            (api.end)();
        }
        if api.encoding() && *api.faces != 0 {
            (api.end)();
        }
        if api.encoding() && (*api.geometry).is_null() && *api.geo_mesh == 0 {
            (api.split)();
        }
    }
    let Pair {
        array: dw,
        indexed: di,
    } = pair;
    let (_, _, indirect, counter, _) = pair.fields();
    let ordinary = !api.icb() && unsafe { *api.pv_mesh == 0 };
    let masked = ordinary
        && (counter != 0 || (indirect != 0 && pair.sparse().is_some()))
        && unsafe { (multi.wanted)(dw, di) } != 0;
    if ordinary && !masked && !pair.live(api) {
        return;
    }
    if masked && unsafe { (api.next_masked)(dw, di) } != 0 {
        return;
    }
    multi.clear_chains();
    if unsafe { (*api.bound).is_null() } {
        unsafe { feo_draw_skip(2, 0, ptr::null_mut()) };
        return;
    }
    if unsafe { !(*api.geometry).is_null() } {
        program = unsafe { *api.geometry };
    } else if program.is_null() {
        program = unsafe { (api.program)(*api.bound) };
    }
    if !pair.resources(api, program) {
        return;
    }
    let mut range = Masked::default();
    if !api.icb() {
        if masked {
            let Some(r) = pair.mask(api) else {
                return;
            };
            range = r;
        } else if !api.encoding() && unsafe { !(*api.next).is_null() } {
            unsafe { (api.prescan)() };
        }
    }
    unsafe {
        if !di.is_null()
            && *api.wide == 0
            && *api.pv_mesh == 0
            && feo_ix_wide_wanted(di.cast(), *api.restart) != 0
            && (feo_draw_api.wide)(di).is_null()
        {
            (api.widen)(di);
        }
        feo_draw_render(dw, di, program, range);
    }
}

const _: () = {
    assert!(size_of::<Features>() == 16 && size_of::<Begin>() == 53 * 8);
};

// Texture view upgrades can terminate the render encoder while binding a
// stage. Check the live encoder before every subsequent stage and replay
// the draw on a fresh pass if necessary. During storage-bound promotion
// only mesh variants can switch pipelines in place.
type Encode = unsafe extern "C-unwind" fn(Encoder);

#[repr(C)]
struct ArgsApi {
    forced: *mut i32,
    flip: *mut i32,
    keep: *mut i32,
    left: *const i32,
    watch: *mut i32,
    tess: *const u64,
    info: *const u64,
    current: *const Program,
    misses: [*mut i32; 4],
    again: *mut i32,
    promoted: *mut i32,
    dump: DrawCheck,
    eligible: unsafe extern "C-unwind" fn(Shader, Shader, Shader) -> i32,
    encode: unsafe extern "C-unwind" fn(Encoder, Shader, i32, i32) -> i32,
    vbuf: unsafe extern "C-unwind" fn(Encoder, usize, u64),
    snapshot: unsafe extern "C-unwind" fn(Shader) -> i32,
    clear: Action,
    mesh: Encode,
    retry: unsafe extern "C-unwind" fn(*const Draw, *const Indexed),
    hazards: unsafe extern "C-unwind" fn(Program),
    check: DrawCheck,
    bias_clamp: Encode,
    alpha: Encode,
    blend: unsafe extern "C-unwind" fn(Encoder, *const u8),
    logic: Encode,
}

unsafe extern "C" {
    static feo_draw_args_api: ArgsApi;
}

unsafe extern "C-unwind" {
    fn feo_draw_live(shader: Shader) -> i32;
    fn feo_draw_skipped(shader: Shader) -> i32;
    fn feo_draw_reload(encoder: Encoder, program: Program, mode: i32) -> *mut c_void;
    fn feo_draw_retry(promoted: i32, exhausted: i32);
    fn feo_draw_fragment(shader: Shader) -> i32;
}

impl ArgsApi {
    fn replay(&self, pair: Pair, snapshot: bool, promoted: bool) {
        if snapshot {
            unsafe { (self.clear)() };
        }
        let counter = if promoted { self.promoted } else { self.again };
        if unsafe { *counter } >= if promoted { 1 } else { 4 } {
            if !promoted {
                unsafe { feo_draw_retry(0, 1) };
            }
            return;
        }
        unsafe {
            feo_draw_retry(i32::from(promoted), 0);
            *counter += 1;
            (self.retry)(pair.array, pair.indexed);
            *counter -= 1;
        }
    }

    fn preserving_lengths(&self, keep: bool, bind: impl FnOnce()) {
        if keep {
            unsafe { *self.keep = 1 };
        }
        bind();
        if keep {
            unsafe { *self.keep = 0 };
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_draw_bind(
    encoder: Encoder,
    program: Program,
    stages: &Stages,
    array: *const Draw,
    indexed: *const Indexed,
    mut pipeline: *mut c_void,
    checked: u8,
    clamp: u8,
    map: *const u8,
    vertex_stage: i32,
) -> *mut c_void {
    let pair = Pair { array, indexed };
    let api = unsafe { &feo_draw_args_api };
    let state = unsafe { &feo_draw_begin_api };
    let active = || unsafe { *state.encoder == encoder };
    let vs = stages.get(0);
    let fs = stages.get(1);
    let [task, mesh, lean] = stages.extra;
    let live = |sh: Shader| !sh.is_null() && unsafe { feo_draw_live(sh) != 0 };
    let skipped = |sh: Shader| !sh.is_null() && unsafe { feo_draw_skipped(sh) != 0 };
    unsafe {
        *api.forced = (api.dump)(program, array, indexed);
        *api.flip = 0;
    }
    let faces = unsafe { *state.faces != 0 && (api.eligible)(ptr::null_mut(), vs, fs) != 0 };
    let geometry = unsafe { *state.geo_mesh != 0 } && (live(vs) || live(lean));
    api.preserving_lengths(geometry || faces, || {
        if !vs.is_null() {
            unsafe {
                (api.encode)(encoder, vs, vertex_stage, 1);
            }
        }
    });
    unsafe {
        if active() && *api.tess != 0 {
            (api.vbuf)(encoder, 14, *api.tess);
            (api.vbuf)(encoder, 15, *api.info);
        }
    }
    let raster = !fs.is_null() && unsafe { *state.discard == 0 } && clamp == 0;
    let snapshot = unsafe { *api.left != 0 && active() && raster && (api.snapshot)(fs) != 0 };
    api.preserving_lengths(faces, || {
        if active() && raster {
            unsafe {
                (api.encode)(encoder, fs, 1, 0);
            }
        }
    });
    unsafe {
        *api.watch = 0;
        if active() && *state.mesh != 0 {
            if !task.is_null() {
                (api.encode)(encoder, task, 3, 0);
            }
            if active() {
                (api.encode)(encoder, mesh, 4, 1);
            }
        }
        if active() && *state.geo_mesh != 0 {
            api.preserving_lengths(geometry || live(vs), || (api.mesh)(encoder));
        }
    }
    if !active() {
        api.replay(pair, snapshot, false);
        return ptr::null_mut();
    }
    if unsafe { *api.flip != 0 } {
        unsafe { *api.flip = 0 };
        if checked != 255 {
            let mode = [state.mesh, state.geo_mesh, state.pv_mesh, state.wide]
                .iter()
                .position(|flag| unsafe { **flag != 0 });
            if let Some(mode) = mode {
                pipeline = unsafe { feo_draw_reload(encoder, program, mode as i32) };
                if pipeline.is_null() {
                    unsafe { *api.misses[mode] = 1 };
                    return ptr::null_mut();
                }
                if mode == 1 && (live(vs) || live(lean)) {
                    api.preserving_lengths(true, || unsafe {
                        if skipped(vs) {
                            (api.encode)(encoder, vs, vertex_stage, 1);
                        }
                        if active() && skipped(lean) {
                            (api.mesh)(encoder);
                        }
                    });
                    if !active() {
                        unsafe { *api.misses[mode] = 1 };
                        return ptr::null_mut();
                    }
                }
            } else if unsafe { *api.current == program } {
                api.replay(pair, snapshot, true);
                return ptr::null_mut();
            }
        }
    }
    unsafe {
        (api.hazards)(program);
        if snapshot {
            (api.check)(program, array, indexed);
        }
        if clamp != 0 {
            (api.bias_clamp)(encoder);
        } else if raster {
            let flags = feo_draw_fragment(fs);
            if flags & 1 != 0 {
                (api.alpha)(encoder);
            }
            if flags & 2 != 0 {
                (api.blend)(encoder, map);
            }
            if flags & 4 != 0 {
                (api.logic)(encoder);
            }
        }
    }
    pipeline
}

const _: () = assert!(size_of::<ArgsApi>() == 28 * 8);
