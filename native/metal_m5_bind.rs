// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Incremental NVN Metal argument encoding. The replay thread owns the shader
//! cache, all arena writes and the generation clocks. The registration lock
//! protects shared texture/sampler tables only, never arena copy or binding.
//! Resolve scarce resources before allocating: a miss must still be able to
//! fall back to the full encoder with the previous argument block intact.

use core::{
    ffi::c_void,
    mem::offset_of,
    ptr, slice,
    sync::atomic::{AtomicI32, AtomicU32, Ordering},
};

type Object = *mut c_void;
const CBUF: u8 = 1;
const SAMP: u8 = 2;
const TEX: u8 = 3;
const SBUFP: u8 = 6;
const UBOP: u8 = 12;
const GEOMETRY: u8 = 21;
const CBSIZE: u8 = 32;
const NONE: u8 = u8::MAX;
const LENGTH_BYTES: usize = 768;
const STAGES: usize = 7;
const COMPUTE: i32 = 5;
const RT: i32 = 6;

#[repr(C)]
#[derive(Default)]
struct Binding {
    kind: u8,
    rw: u8,
    dtt: u8,
    dpf: u8,
    reg: u16,
    aid: u16,
    off: u16,
    n: u16,
    soff: u16,
    sreg: u8,
    f1d: u8,
    atom: u8,
    fixw: u16,
    bw: u8,
    raw_id: u8,
    tbx: u16,
    sbx: u8,
    image_read: u8,
    ptex: u8,
}

#[repr(C)]
#[derive(Default)]
struct Buffer {
    stage: i32,
    slot: i32,
    addr: u64,
    size: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Block {
    buffer: Object,
    cpu: *mut u8,
    gpu: u64,
    off: usize,
}

#[repr(C)]
#[derive(Default)]
struct Writes {
    addresses: [u64; 8],
    lengths: [u64; 8],
    storage_addr: [u64; 8],
    storage_len: [u64; 8],
    storage_reg: [u8; 8],
}

// These three runs of trivially stored ivars are addressed relative to
// their first field. The bridge checks the spans on the active class. No
// assumption about the superclass size or ARC object offsets is needed.
#[repr(C)]
#[derive(Default)]
struct Cache {
    rw: *mut Writes,
    handle_gen: u64,
    handle_pool: u64,
    driver_cpu: *mut u8,
    driver_epoch: u64,
    size_gen: u64,
    size_epoch: u64,
    lengths: *mut u32,
    length_epoch: u64,
    sparse_epoch: u64,
    sparse_gen: u64,
    vertex_gen: u64,
    block: Block,
    pass: u64,
    epoch: u64,
    snapshot: u64,
    command: u64,
    push: u64,
    pool: u64,
    args: u64,
    bind: u64,
    other: u64,
    tex: u64,
    samp: u64,
    storage: u64,
    uniform: u64,
    mesh_c0: u64,
}

#[repr(C)]
#[derive(Default)]
struct Plans {
    tex: [u8; 24],
    combined: [u8; 24],
    samp: [u8; 16],
    storage: [u8; 16],
    push: [u8; 4],
    pushed_buffers: [u8; 24],
    count: u8,
    ix: [u8; 23],
    pool: [u8; 8],
    uniform: [u8; 16],
    geo_count: u8,
    geo: [u8; 23],
}

#[repr(C)]
#[derive(Default)]
struct Flags {
    cbuf_only: u8,
    pool_ok: u8,
    pool_count: u8,
    ad: u8,
    write_count: u8,
    lock: u8,
    used_queue: u8,
    skipped_lengths: u8,
    uses_push: u8,
    slots_ok: u8,
    textures: u8,
    combined: u8,
    samplers: u8,
    storage: u8,
    storage_writes: u8,
    overflow: u8,
    push_ok: u8,
    push_count: u8,
    pushed_buffers: u8,
    push_lengths: u8,
    samples: u8,
    sizes: u8,
    other: u8,
    direct: u8,
    size_slot: u8,
    global_slot: u8,
    driver_slot: u8,
    length_slot: u8,
    lengths_ok: u8,
}

#[repr(C)]
struct Clocks {
    arena: *const u64,
    snapshot: *const u64,
    command: *const u64,
    handles: *const u64,
    sparse: *const u64,
    sparse_gen: *const u64,
    pass: *const u64,
    pool: *const u64,
    draw: *const u64,
    feedback_pool: *const u64,
    seq: *const u64,
    push: *const [u64; 2],
    mesh_gpu: *const u64,
    mesh_cpu: *const *mut u8,
    mesh_dim: *const [u32; 3],
    geometry: *const [u64; 5],
    mesh: *const usize,
    instance: *const u32,
    samples: *const u32,
    feedback: *const i32,
    rebind: *const i32,
    check: *const i32,
    geo_only: *const i32,
    keep_lengths: *const i32,
    watch: *const i32,
    border: *const AtomicI32,
    rect: *const AtomicI32,
    args: *const [u64; STAGES],
    bind: *const [u64; STAGES],
    uniform: *const [u64; STAGES],
    sizes: *const [u64; STAGES],
    tex: *const [u64; STAGES],
    samp: *const [u64; STAGES],
    storage: *const [u64; STAGES],
    other: *const [u64; STAGES],
    ubo_slots: *const [[u64; 16]; STAGES],
    ssbo_slots: *const [[u64; 16]; STAGES],
    tex_slots: *const [[u64; 256]; STAGES],
    samp_slots: *const [[u64; 128]; STAGES],
    ubo: *const [[Buffer; 16]; STAGES],
    ssbo: *const [[Buffer; 16]; STAGES],
    constants: *const [[u8; 2048]; 2],
    wrote: *mut [u64; STAGES],
    patches: *mut u64,
    reuse: *mut u64,
    encodes: *mut u64,
    read_gen: *const u64,
    mesh_buffer: *const Object,
    push_cache: *mut [PushCache; 2],
    driver0_cache: *mut [Driver0Cache; STAGES],
    driver2_cache: *mut [[[Driver2Cache; 2]; 2]; STAGES],
    images: *const [u64; STAGES],
    acceleration: *const [u64; STAGES],
    tex_base: *const i32,
    samp_base: *const i32,
    textures: *const [[u64; 256]; STAGES],
    image_handles: *const [[u64; 32]; STAGES],
    samplers: *const [[u64; 128]; STAGES],
}

#[repr(C)]
struct Input {
    shader: Object,
    encoder: Object,
    rt: *const c_void,
    cache: *mut Cache,
    plans: *mut Plans,
    flags: *mut Flags,
    bindings: *const Binding,
    instance: *mut u32,
    dimensions: *mut [u32; 3],
    handle_mask: *mut u16,
    cb_mask: *mut u16,
    live: *const AtomicU32,
    stage: i32,
    vertex: i32,
    nb: i32,
    ro: u32,
    mesh_kind: u8,
    driver: u8,
    handles: u8,
    pool: u8,
    border: u8,
    lengths: u8,
    no_slots: u8,
    discover: u8,
    bias_count: u16,
    lengths_fit: u8,
    driver2: u8,
    dynamic: u8,
}

const _: () = {
    assert!(size_of::<Binding>() == 28 && offset_of!(Binding, sbx) == 24);
    assert!(size_of::<Buffer>() == 24 && offset_of!(Buffer, addr) == 8);
    assert!(size_of::<Writes>() == 264);
    assert!(size_of::<Block>() == 32);
    assert!(size_of::<Cache>() == 240 && offset_of!(Cache, block) == 96);
    assert!(size_of::<Plans>() == 180 && offset_of!(Plans, count) == 108);
    assert!(size_of::<Flags>() == 29 && offset_of!(Flags, push_ok) == 16);
    assert!(size_of::<Input>() == 128);
    assert!(size_of::<Clocks>() == 464);
};

#[repr(C)]
struct IndexPlan {
    mask: u16,
    size_table: u8,
    other: u8,
    direct: u8,
    size_slot: u8,
    global_slot: u8,
    driver_slot: u8,
    count: u8,
}
#[repr(C)]
struct SlotPlan {
    ok: u8,
    tex: u8,
    combined: u8,
    samp: u8,
    storage: u8,
}
#[repr(C)]
struct PushPlan {
    ok: u8,
    count: u8,
    storage: u8,
    lengths: u8,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Mapping {
    buffer: Object,
    offset: u64,
    gpu: u64,
    len: u64,
    whole: i32,
}
impl Mapping {
    fn room(self) -> u64 {
        self.len.saturating_sub(self.offset)
    }
}

unsafe extern "C" {
    fn feo_buffer_indices(
        b: *const Binding,
        count: i32,
        mesh: i32,
        ix: *mut [u8; 23],
        by_reg: *mut [u8; 16],
    ) -> IndexPlan;
    fn feo_buffer_uniforms(b: *const Binding, count: i32, mask: *mut u16) -> u8;
    fn feo_buffer_pool(b: *const Binding, count: i32, ix: *mut [u8; 8]) -> u8;
    fn feo_buffer_uses_push(b: *const Binding, count: i32) -> i32;
    fn feo_buffer_slots(
        b: *const Binding,
        count: i32,
        tex: *mut [u8; 24],
        combined: *mut [u8; 24],
        samp: *mut [u8; 16],
        storage: *mut [u8; 16],
    ) -> SlotPlan;
    fn feo_buffer_push(
        b: *const Binding,
        count: i32,
        lengths: i32,
        ids: *mut [u8; 4],
        storage: *mut [u8; 24],
    ) -> PushPlan;
    fn feo_m5_ab_arena(len: usize) -> Block;
    fn feo_m5_ab_length(shader: Object) -> usize;
    fn feo_m5_ab_bind(input: &Input, block: &Block);
    fn feo_m5_ab_cb(input: &Input, b: *const Binding, generation: u64) -> u64;
    fn feo_m5_ab_global(slot: *mut u64);
    fn feo_m5_ab_low(value: u64, slot: i32);
    fn feo_m5_ab_gen() -> u64;
    fn feo_m5_ab_busy() -> i32;
    fn feo_m5_ab_ounce() -> i32;
    fn feo_m5_ab_report() -> i32;
    fn feo_m5_ab_sync(input: &Input, discover: i32);
    fn feo_m5_ab_render(encoder: Object) -> i32;
    fn feo_m5_ab_note_write(addr: u64, len: u64);
    fn feo_m5_ab_writes(shader: Object) -> *mut Writes;
    fn feo_m5_ab_lock();
    fn feo_m5_ab_unlock();
    fn feo_m5_ab_pool(b: &Binding) -> u64;
    fn feo_m5_ab_geometry(shader: Object);
    fn feo_m5_ab_border() -> i32;
    fn feo_m5_ab_texture(stage: i32, b: &Binding, out: *mut u64) -> i32;
    fn feo_m5_ab_sampler(input: &Input, b: &Binding, rect: i32, out: *mut u64) -> i32;
    fn feo_m5_ab_zero() -> u64;
    fn feo_m5_ab_lookup(
        stage: i32,
        reg: i32,
        addr: u64,
        size: u64,
        generation: u64,
        mode: i32,
        mapping: &mut Mapping,
    ) -> i32;
    fn feo_m5_ab_span(addr: u64) -> u64;
    fn feo_m5_ab_note(shader: Object, b: &Binding, u: *const Buffer, room: u64);
    fn feo_m5_ab_note_addr(shader: Object, b: &Binding, addr: u64, hit: i32, whole: i32);
    fn feo_m5_ab_snapshot() -> i32;
    fn feo_m5_ab_queued(shader: Object, addr: u64, size: u64) -> i32;
    fn feo_m5_ab_sparse(table: *mut u32, b: &Binding, addr: u64, size: u64, room: u64) -> u64;
    fn feo_m5_ab_room(buffer: Object, offset: u64) -> u64;
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
struct Dirty {
    registers: u32,
    sizes: bool,
}

// Iterate only the set bits. The replay keeps per-register clocks precisely
// so an unrelated change at the same stage can use the old block as-is.
fn bits(mut mask: u32) -> impl Iterator<Item = usize> {
    core::iter::from_fn(move || {
        if mask == 0 {
            return None;
        }
        let idx = mask.trailing_zeros() as usize;
        mask &= mask - 1;
        Some(idx)
    })
}

fn changed(mask: u16, generations: &[u64; 16], kept: u64) -> u32 {
    bits(mask.into()).fold(0, |dirty, r| {
        dirty | (u32::from(generations[r] > kept) << r)
    })
}

fn dirty_uniforms(
    c: &Cache,
    f: &Flags,
    ix_ok: bool,
    mask: u16,
    slots: &[u64; 16],
    sizes: u64,
    arena: u64,
) -> Dirty {
    let sizes = !ix_ok || (f.sizes != 0 && (c.size_gen != sizes || c.size_epoch != arena));
    let registers = if ix_ok && f.other == 0 {
        changed(mask, slots, c.uniform)
    } else {
        u32::MAX
    };
    Dirty { registers, sizes }
}

fn push_addr(bytes: &[u8], off: u16) -> u64 {
    let offset = usize::from(off);
    let Some(word) = bytes.get(offset..offset + 8) else {
        return 0;
    };
    handle_addr(u64::from_le_bytes(word.try_into().unwrap()))
}

fn length_words(len: u64, off: u64) -> [u32; 2] {
    if off > len {
        return [0; 2];
    }
    let before = off >> 2;
    let total = before + ((len - off) >> 2);
    [
        before.min(u64::from(u32::MAX)) as u32,
        total.min(u64::from(u32::MAX)) as u32,
    ]
}

fn record_length(table: *mut u32, b: &Binding, mapping: Mapping) {
    if !table.is_null() && b.sbx != 0 {
        let words = length_words(mapping.len, mapping.offset);
        // The bounded-storage ABI puts the 32 pairs before sparse-page data.
        unsafe {
            table
                .add(2 * usize::from(b.sbx - 1))
                .cast::<[u32; 2]>()
                .write(words);
        }
    }
}

impl Block {
    fn copy(cpu: *const u8, bytes: usize) -> Self {
        unsafe {
            let block = feo_m5_ab_arena(bytes);
            ptr::copy_nonoverlapping(cpu, block.cpu, bytes);
            block
        }
    }

    fn slot(&self, aid: u16) -> *mut u64 {
        unsafe { self.cpu.cast::<u64>().add(usize::from(aid)) }
    }

    fn address(&self, aid: u16, value: u64) {
        unsafe {
            self.slot(aid).write(value);
            if value < 0x100000 {
                feo_m5_ab_low(value, aid.into());
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResultKind {
    Bound,
    Miss,
    EncoderChanged,
}

struct RegistrationLock;
impl RegistrationLock {
    fn acquire() -> Self {
        unsafe { feo_m5_ab_lock() };
        Self
    }
}
impl Drop for RegistrationLock {
    fn drop(&mut self) {
        unsafe { feo_m5_ab_unlock() }
    }
}

// All pointers belong to the synchronously executing replay, arena or
// immutable reflection. Keep cache borrows short: callbacks can update
// either the clocks or the shader while resolving a resource.
struct Encoder<'a> {
    g: &'a Clocks,
    i: &'a Input,
    st: usize,
    bindings: &'a [Binding],
}

impl Encoder<'_> {
    fn cache(&self) -> &Cache {
        unsafe { &*self.i.cache }
    }
    fn flags(&self) -> &Flags {
        unsafe { &*self.i.flags }
    }
    fn plans(&self) -> &Plans {
        unsafe { &*self.i.plans }
    }
    fn binding(&self, index: u8) -> &Binding {
        &self.bindings[usize::from(index)]
    }
    fn live_lengths(&self) -> bool {
        unsafe { (*self.i.live).load(Ordering::Relaxed) != 0 }
    }
    fn compute(&self) -> usize {
        usize::from(self.i.stage == COMPUTE)
    }
    fn render(&self) -> bool {
        unsafe { feo_m5_ab_render(self.i.encoder) != 0 }
    }
    fn checked(&self) -> bool {
        unsafe { *self.g.check != 0 }
    }
    fn uniform_only(&self) -> bool {
        if self.checked() {
            return false;
        }
        unsafe {
            let f = &mut *self.i.flags;
            if f.cbuf_only == 0 {
                f.cbuf_only = feo_buffer_uniforms(self.i.bindings, self.i.nb, self.i.handle_mask);
            }
            f.cbuf_only == 1
        }
    }
    fn ensure_plan(&self) {
        unsafe {
            let p = &mut *self.i.plans;
            if p.count != 0 {
                return;
            }
            let plan = feo_buffer_indices(
                self.i.bindings,
                self.i.nb,
                self.i.mesh_kind.into(),
                &mut p.ix,
                &mut p.uniform,
            );
            *self.i.cb_mask = plan.mask;
            let f = &mut *self.i.flags;
            f.sizes = plan.size_table;
            f.other = plan.other;
            f.direct = plan.direct;
            f.size_slot = plan.size_slot;
            f.global_slot = plan.global_slot;
            f.driver_slot = plan.driver_slot;
            p.count = plan.count;
        }
    }
    fn pool_allowed(&self) -> bool {
        if self.checked() {
            return false;
        }
        unsafe {
            let f = &mut *self.i.flags;
            if f.pool_ok == 0 {
                let n = if self.i.handles != 0 {
                    NONE
                } else {
                    feo_buffer_pool(self.i.bindings, self.i.nb, &raw mut (*self.i.plans).pool)
                };
                if n != NONE {
                    f.pool_count = n;
                }
                f.pool_ok = if n == NONE { 2 } else { 1 };
            }
            f.pool_ok == 1
        }
    }
    fn slots_allowed(&self) -> bool {
        if self.checked() {
            return false;
        }
        if self.flags().slots_ok == 0 {
            let eligible = self.uniform_only() && self.i.no_slots == 0;
            unsafe {
                let f = &mut *self.i.flags;
                f.slots_ok = 2;
                if eligible {
                    let p = &mut *self.i.plans;
                    let plan = feo_buffer_slots(
                        self.i.bindings,
                        self.i.nb,
                        &mut p.tex,
                        &mut p.combined,
                        &mut p.samp,
                        &mut p.storage,
                    );
                    if plan.ok != 0 {
                        f.textures = plan.tex;
                        f.combined = plan.combined;
                        f.samplers = plan.samp;
                        f.storage = plan.storage;
                        f.slots_ok = 1;
                    }
                }
            }
        }
        self.flags().slots_ok == 1
    }
    fn push_allowed(&self) -> bool {
        if self.checked() {
            return false;
        }
        if self.flags().push_ok == 0 {
            let eligible = self.uniform_only();
            unsafe {
                let f = &mut *self.i.flags;
                f.push_ok = 2;
                if eligible {
                    let p = &mut *self.i.plans;
                    let plan = feo_buffer_push(
                        self.i.bindings,
                        self.i.nb,
                        self.i.lengths.into(),
                        &mut p.push,
                        &mut p.pushed_buffers,
                    );
                    if plan.ok != 0 {
                        f.push_count = plan.count;
                        f.pushed_buffers = plan.storage;
                        f.push_lengths = plan.lengths;
                        f.push_ok = 1;
                    }
                }
            }
        }
        self.flags().push_ok == 1
    }
    fn handles_clean(&self) -> bool {
        unsafe {
            let mask = *self.i.handle_mask;
            mask == 0
                || (feo_m5_ab_busy() == 0
                    && self.cache().handle_gen == *self.g.handles
                    && self.cache().handle_pool == feo_m5_ab_gen()
                    && changed(mask, &(*self.g.ubo_slots)[self.st], self.cache().uniform) == 0)
        }
    }
    fn dirty(&self, force: bool) -> Dirty {
        unsafe {
            if !force && self.cache().uniform == (*self.g.uniform)[self.st] {
                return Dirty::default();
            }
            dirty_uniforms(
                self.cache(),
                self.flags(),
                self.plans().count != NONE,
                *self.i.cb_mask,
                &(*self.g.ubo_slots)[self.st],
                (*self.g.sizes)[self.st],
                *self.g.arena,
            )
        }
    }
    fn replay(&self, storage_only: bool) {
        unsafe {
            let Some(writes) = self.cache().rw.as_ref() else {
                return;
            };
            if !storage_only {
                for j in 0..usize::from(self.flags().write_count) {
                    feo_m5_ab_note_write(writes.addresses[j], writes.lengths[j]);
                }
            }
            for j in 0..usize::from(self.flags().storage_writes) {
                if writes.storage_len[j] != 0 {
                    feo_m5_ab_note_write(writes.storage_addr[j], writes.storage_len[j]);
                }
            }
        }
    }
    fn reuse(&self) -> ResultKind {
        self.replay(false);
        unsafe {
            feo_m5_ab_bind(self.i, &self.cache().block);
            *self.g.reuse = (*self.g.reuse).wrapping_add(1);
        }
        ResultKind::Bound
    }
    fn copy(&self) -> Block {
        Block::copy(self.cache().block.cpu, unsafe {
            feo_m5_ab_length(self.i.shader)
        })
    }
    fn copy_lengths(&self, block: &Block, aid: u8) -> *mut u32 {
        let t = Block::copy(self.cache().lengths.cast(), LENGTH_BYTES);
        block.address(aid.into(), t.gpu);
        t.cpu.cast()
    }
    fn bind_patch(&self, block: Block, geo: bool, lengths: *mut u32) -> ResultKind {
        unsafe {
            feo_m5_ab_bind(self.i, &block);
            let c = &mut *self.i.cache;
            c.block = block;
            c.epoch = *self.g.arena;
            c.snapshot = *self.g.snapshot;
            if !geo {
                c.command = *self.g.command;
            }
            c.uniform = (*self.g.uniform)[self.st];
            c.size_gen = (*self.g.sizes)[self.st];
            c.size_epoch = *self.g.arena;
            if !lengths.is_null() {
                c.lengths = lengths;
                c.length_epoch = *self.g.arena;
            }
            (*self.g.wrote)[self.st] = *self.g.seq;
            *self.g.patches = (*self.g.patches).wrapping_add(1);
        }
        ResultKind::Bound
    }
    fn patch_uniforms(&self, block: &Block, dirty: Dirty) {
        let p = self.plans();
        let f = self.flags();
        unsafe {
            if dirty.registers != 0 || dirty.sizes {
                let generation = feo_m5_ab_gen();
                if p.count != NONE && f.direct != 0 {
                    for r in bits(dirty.registers) {
                        let b = self.binding(p.uniform[r]);
                        block.address(b.aid, feo_m5_ab_cb(self.i, b, generation));
                    }
                    if dirty.sizes && f.sizes != 0 {
                        block.address(
                            f.size_slot.into(),
                            feo_m5_ab_cb(self.i, ptr::null(), generation),
                        );
                    }
                } else {
                    let count = if p.count == NONE {
                        self.bindings.len()
                    } else {
                        usize::from(p.count - 1)
                    };
                    for j in 0..count {
                        let b = if p.count == NONE {
                            &self.bindings[j]
                        } else {
                            self.binding(p.ix[j])
                        };
                        match b.kind {
                            CBUF => {
                                if b.reg < 16 {
                                    let skipped = if dirty.registers == u32::MAX {
                                        (*self.g.ubo_slots)[self.st][usize::from(b.reg)]
                                            <= self.cache().uniform
                                    } else {
                                        dirty.registers & (1 << b.reg) == 0
                                    };
                                    if skipped {
                                        continue;
                                    }
                                }
                                block.address(b.aid, feo_m5_ab_cb(self.i, b, generation));
                            }
                            CBSIZE if dirty.sizes => {
                                block.address(b.aid, feo_m5_ab_cb(self.i, ptr::null(), generation))
                            }
                            _ => {}
                        }
                    }
                }
            }
            if f.global_slot != NONE {
                let slot = block.slot(f.global_slot.into());
                feo_m5_ab_global(slot);
                if *slot < 0x100000 {
                    feo_m5_ab_low(*slot, f.global_slot.into());
                }
            }
        }
    }
    fn instance_dirty(&self) -> bool {
        self.i.stage != COMPUTE
            && self.i.driver != 0
            && unsafe { *self.i.instance != *self.g.instance }
    }
    fn patch_driver(&self, block: &Block) {
        unsafe {
            let Block { cpu, gpu, .. } = self.driver0();
            block.address(self.flags().driver_slot.into(), gpu);
            (*self.i.cache).driver_cpu = cpu;
            (*self.i.cache).driver_epoch = *self.g.arena;
            *self.i.instance = *self.g.instance;
        }
    }
    fn patch_cb(&self) -> ResultKind {
        if !self.handles_clean() {
            return ResultKind::Miss;
        }
        self.ensure_plan();
        let instance = self.instance_dirty();
        if instance && (self.i.mesh_kind != 0 || self.flags().driver_slot == NONE) {
            return ResultKind::Miss;
        }
        let dirty = self.dirty(true);
        if dirty == Dirty::default() && !instance {
            let result = self.reuse();
            unsafe {
                (*self.i.cache).uniform = (*self.g.uniform)[self.st];
            }
            return result;
        }
        let block = self.copy();
        self.patch_uniforms(&block, dirty);
        if instance {
            self.patch_driver(&block);
        }
        self.replay(false);
        self.bind_patch(block, false, ptr::null_mut())
    }
    fn patch_pool(&self, render: bool) -> ResultKind {
        if (self.st == 1 && unsafe { *self.g.feedback_pool == *self.g.draw })
            || !self.handles_clean()
        {
            return ResultKind::Miss;
        }
        let mut changed = 0;
        let mut values = [0u64; 8];
        let generation;
        {
            let _lock = RegistrationLock::acquire();
            for (j, value) in values
                .iter_mut()
                .enumerate()
                .take(self.flags().pool_count.into())
            {
                let b = self.binding(self.plans().pool[j]);
                unsafe {
                    *value = feo_m5_ab_pool(b);
                    if *value != self.cache().block.slot(b.aid).read() {
                        changed |= 1 << j;
                    }
                }
            }
            generation = unsafe { *self.g.pool };
        }
        if render && !self.render() {
            return ResultKind::EncoderChanged;
        }
        if changed == 0 {
            unsafe {
                (*self.i.cache).pool = generation;
            }
            if self.cache().uniform == unsafe { (*self.g.uniform)[self.st] } {
                return self.reuse();
            }
            return self.patch_cb();
        }
        self.ensure_plan();
        let dirty = self.dirty(false);
        let block = self.copy();
        for j in bits(changed) {
            block.address(self.binding(self.plans().pool[j]).aid, values[j]);
        }
        self.patch_uniforms(&block, dirty);
        self.replay(false);
        let result = self.bind_patch(block, false, ptr::null_mut());
        unsafe {
            (*self.i.cache).pool = generation;
        }
        result
    }
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
struct SlotMask {
    textures: u32,
    combined: u32,
    samplers: u32,
    storage: u32,
}
impl SlotMask {
    fn reads_tables(self) -> bool {
        self.textures | self.combined | self.samplers != 0
    }
}

fn slot_mask(bindings: &[Binding], indices: &[u8], clocks: &[u64], kept: u64) -> u32 {
    let mut mask = 0;
    for (j, &index) in indices.iter().enumerate() {
        let b = &bindings[usize::from(index)];
        if clocks[usize::from(b.reg)] > kept {
            mask |= 1 << j;
        }
    }
    mask
}

fn sampler_mask(
    bindings: &[Binding],
    indices: &[u8],
    sampler: Option<(&[u64; 128], u64)>,
    paired: Option<(&[u64; 256], u64)>,
) -> u32 {
    let mut mask = 0;
    for (j, &index) in indices.iter().enumerate() {
        let b = &bindings[usize::from(index)];
        if let Some((slots, kept)) = sampler
            && b.kind == SAMP
            && slots[usize::from(b.reg)] > kept
        {
            mask |= 1 << j;
        }
        // A separate sampler may change rect/anisotropy state when the
        // texture it samples changes, even with the same sampler handle.
        if let Some((slots, kept)) = paired
            && b.ptex != 0
            && let Some(t) = bindings.get(usize::from(b.ptex - 1))
            && t.kind == TEX
            && slots
                .get(usize::from(t.reg))
                .is_some_and(|&generation| generation > kept)
        {
            mask |= 1 << j;
        }
    }
    mask
}

#[derive(Default, Clone, Copy)]
struct StorageSlot {
    gpu: u64,
    addr: u64,
    len: u64,
    writable: bool,
}

#[repr(i32)]
#[derive(Clone, Copy)]
enum Lookup {
    Buffer,
    Pushed,
    Geometry,
    Direct,
    Uniform,
}

fn writable(binding: &Binding, read_only: u32) -> bool {
    binding.rw != 0 && (binding.reg >= 32 || read_only & (1 << binding.reg) == 0)
}

impl Encoder<'_> {
    fn lookup(
        &self,
        b: &Binding,
        addr: u64,
        size: u64,
        generation: u64,
        mode: Lookup,
    ) -> Option<Mapping> {
        if addr == 0 {
            return None;
        }
        let mut mapping = Mapping::default();
        let hit = unsafe {
            feo_m5_ab_lookup(
                self.i.stage,
                b.reg.into(),
                addr,
                size,
                generation,
                mode as i32,
                &mut mapping,
            )
        };
        (hit != 0).then_some(mapping)
    }
    fn first_buffer(
        &self,
        b: &Binding,
        u: &Buffer,
        generation: u64,
        mode: Lookup,
    ) -> Option<Mapping> {
        self.lookup(b, u.addr, u.size, generation, mode)
            .or_else(|| {
                if u.size <= 1 {
                    return None;
                }
                let span = unsafe { feo_m5_ab_span(u.addr) }.saturating_sub(u.addr);
                let clamped = if span != 0 && span < u.size { span } else { 1 };
                self.lookup(b, u.addr, clamped, generation, Lookup::Direct)
                    .or_else(|| {
                        if clamped > 1 {
                            self.lookup(b, u.addr, 1, generation, Lookup::Direct)
                        } else {
                            None
                        }
                    })
                    .inspect(|m| {
                        if matches!(mode, Lookup::Buffer) {
                            unsafe {
                                feo_m5_ab_partial(u.addr, u.size, m.len.wrapping_sub(m.offset));
                            }
                        }
                    })
            })
    }

    fn patch_push(&self) -> ResultKind {
        if !self.handles_clean() {
            return ResultKind::Miss;
        }
        self.ensure_plan();
        let instance = self.instance_dirty();
        if instance && (self.i.mesh_kind != 0 || self.flags().driver_slot == NONE) {
            return ResultKind::Miss;
        }
        let count = usize::from(self.flags().pushed_buffers);
        let need = self.i.lengths != 0 && count != 0 && self.flags().skipped_lengths == 0;
        if need
            && (self.cache().lengths.is_null()
                || self.cache().length_epoch != unsafe { *self.g.arena }
                || self.flags().push_lengths == NONE)
        {
            return ResultKind::Miss;
        }
        let mut entries = [(0, Mapping::default()); 24];
        let generation = unsafe { feo_m5_ab_gen() };
        for (j, entry) in entries[..count].iter_mut().enumerate() {
            let b = self.binding(self.plans().pushed_buffers[j]);
            let addr = push_addr(unsafe { &(*self.g.constants)[self.compute()] }, b.off);
            let mut mapped = if addr == 0 {
                Mapping::default()
            } else {
                let Some(mapped) = self.lookup(b, addr, 0, generation, Lookup::Pushed) else {
                    return ResultKind::Miss;
                };
                mapped
            };
            unsafe {
                feo_m5_ab_note_addr(self.i.shader, b, addr, i32::from(addr != 0), mapped.whole);
            }
            if self.i.lengths != 0 && self.flags().skipped_lengths != 0 && self.live_lengths() {
                return ResultKind::Miss;
            }
            if addr == 0 {
                mapped.gpu = unsafe { feo_m5_ab_zero() };
            }
            *entry = (addr, mapped);
        }

        let dirty = self.dirty(false);
        let block = self.copy();
        let push_count = usize::from(self.flags().push_count);
        if push_count != 0 {
            let gpu = self.push_block().gpu;
            for &aid in &self.plans().push[..push_count] {
                block.address(aid.into(), gpu);
            }
        }
        let lengths = if need {
            self.copy_lengths(&block, self.flags().push_lengths)
        } else {
            ptr::null_mut()
        };
        let mut writers = 0;
        for (j, &(addr, mapped)) in entries[..count].iter().enumerate() {
            let b = self.binding(self.plans().pushed_buffers[j]);
            block.address(b.aid, mapped.gpu);
            record_length(lengths, b, mapped);
            if b.rw != 0 && addr != 0 {
                unsafe {
                    feo_m5_ab_note_write(addr, mapped.room());
                    if let Some(w) = feo_m5_ab_writes(self.i.shader).as_mut() {
                        w.addresses[writers] = addr;
                        w.lengths[writers] = mapped.room();
                        writers += 1;
                    } else {
                        (*self.i.flags).overflow = 1;
                    }
                }
            }
        }
        unsafe {
            (*self.i.flags).write_count = writers as u8;
        }
        self.replay(true);
        self.patch_uniforms(&block, dirty);
        if instance {
            self.patch_driver(&block);
        }
        let result = self.bind_patch(block, false, lengths);
        unsafe {
            let c = &mut *self.i.cache;
            c.push = (*self.g.push)[self.compute()];
            c.args = (*self.g.args)[self.st];
            c.bind = (*self.g.bind)[self.st];
        }
        result
    }

    fn slot_changes(&self) -> Option<SlotMask> {
        let f = self.flags();
        let p = self.plans();
        let cache = self.cache();
        let g = self.g;
        let st = self.st;
        let mut dirty = SlotMask::default();
        unsafe {
            let border = self.i.border != 0
                && ((*g.border).load(Ordering::Relaxed) != 0 || feo_m5_ab_border() != 0);
            let tex = cache.tex != (*g.tex)[st];
            let samp = cache.samp != (*g.samp)[st];
            if border && (tex || samp) {
                return None;
            }
            let slots = &(*g.tex_slots)[st];
            if tex {
                dirty.textures = slot_mask(
                    self.bindings,
                    &p.tex[..usize::from(f.textures)],
                    slots,
                    cache.tex,
                );
                dirty.combined = slot_mask(
                    self.bindings,
                    &p.combined[..usize::from(f.combined)],
                    slots,
                    cache.tex,
                );
            }
            if samp || dirty.textures != 0 {
                dirty.samplers = sampler_mask(
                    self.bindings,
                    &p.samp[..usize::from(f.samplers)],
                    samp.then_some((&(*g.samp_slots)[st], cache.samp)),
                    (dirty.textures != 0).then_some((slots, cache.tex)),
                );
            }
            if cache.storage != (*g.storage)[st] {
                dirty.storage = slot_mask(
                    self.bindings,
                    &p.storage[..usize::from(f.storage)],
                    &(*g.ssbo_slots)[st],
                    cache.storage,
                );
            }
            if dirty.storage != 0
                && self.i.lengths != 0
                && (f.skipped_lengths == 0 || self.live_lengths())
            {
                return None;
            }
            if dirty.reads_tables() && st == 1 && *g.feedback != 0 {
                return None;
            }
        }
        Some(dirty)
    }
    fn update_slots(&self) {
        unsafe {
            let c = &mut *self.i.cache;
            c.args = (*self.g.args)[self.st];
            c.bind = (*self.g.bind)[self.st];
            c.tex = (*self.g.tex)[self.st];
            c.samp = (*self.g.samp)[self.st];
            c.storage = (*self.g.storage)[self.st];
            c.uniform = (*self.g.uniform)[self.st];
        }
    }
    fn patch_slots(&self, render: bool) -> ResultKind {
        if !self.handles_clean() {
            return ResultKind::Miss;
        }
        self.ensure_plan();
        let Some(changes) = self.slot_changes() else {
            return ResultKind::Miss;
        };
        let rect = unsafe { (*self.g.rect).load(Ordering::Relaxed) };
        let dirty = self.dirty(false);
        if changes == SlotMask::default() && dirty == Dirty::default() {
            let result = self.reuse();
            self.update_slots();
            return result;
        }
        let p = self.plans();
        let generation = unsafe { feo_m5_ab_gen() };
        let mut storage = [StorageSlot::default(); 16];
        if changes.storage != 0 {
            let check = self.i.stage == COMPUTE && unsafe { feo_m5_ab_snapshot() != 0 };
            for j in bits(changes.storage) {
                let b = self.binding(p.storage[j]);
                let u = unsafe { &(*self.g.ssbo)[self.st][usize::from(b.reg)] };
                let write = writable(b, self.i.ro);
                let mapping = self.lookup(b, u.addr, u.size, generation, Lookup::Buffer);
                let room = mapping.map_or(0, Mapping::room);
                if u.addr != 0 && u.size > room {
                    return ResultKind::Miss;
                }
                unsafe {
                    feo_m5_ab_note(self.i.shader, b, u, room);
                }
                if self.i.lengths != 0 && self.live_lengths() {
                    return ResultKind::Miss;
                }
                let slot = &mut storage[j];
                slot.writable = write;
                if let Some(m) = mapping {
                    if check
                        && !write
                        && (1..=131072).contains(&u.size)
                        && unsafe { feo_m5_ab_queued(self.i.shader, u.addr, u.size) != 0 }
                    {
                        return ResultKind::Miss;
                    }
                    slot.gpu = m.gpu;
                    if write {
                        slot.addr = u.addr;
                        slot.len = if u.size != 0 {
                            u.size
                        } else {
                            unsafe { feo_m5_ab_room(m.buffer, m.offset) }.min(room)
                        };
                    }
                } else {
                    slot.gpu = unsafe { feo_m5_ab_zero() };
                }
            }
        }
        let mut textures = [0; 24];
        let mut combined = [0; 24];
        let mut samplers = [0; 16];
        if changes.reads_tables() {
            let lock = RegistrationLock::acquire();
            for j in bits(changes.textures) {
                if unsafe {
                    feo_m5_ab_texture(self.i.stage, self.binding(p.tex[j]), &mut textures[j])
                } == 0
                {
                    return ResultKind::Miss;
                }
            }
            for j in bits(changes.combined) {
                if unsafe {
                    feo_m5_ab_sampler(self.i, self.binding(p.combined[j]), rect, &mut combined[j])
                } == 0
                {
                    return ResultKind::Miss;
                }
            }
            for j in bits(changes.samplers) {
                if unsafe {
                    feo_m5_ab_sampler(self.i, self.binding(p.samp[j]), rect, &mut samplers[j])
                } == 0
                {
                    return ResultKind::Miss;
                }
            }
            drop(lock);
            if render && !self.render() {
                return ResultKind::EncoderChanged;
            }
        }

        let block = self.copy();
        for (mask, ix, values) in [
            (changes.textures, p.tex.as_slice(), textures.as_slice()),
            (changes.combined, p.combined.as_slice(), combined.as_slice()),
            (changes.samplers, p.samp.as_slice(), samplers.as_slice()),
        ] {
            for j in bits(mask) {
                let b = self.binding(ix[j]);
                unsafe {
                    block.slot(b.aid).write(values[j]);
                }
            }
        }
        for j in bits(changes.storage) {
            let b = self.binding(p.storage[j]);
            let slot = storage[j];
            block.address(b.aid, slot.gpu);
            if slot.writable
                && let Some(w) = unsafe { self.cache().rw.as_mut() }
            {
                for k in 0..usize::from(self.flags().storage_writes) {
                    if w.storage_reg[k] == b.reg as u8 {
                        w.storage_addr[k] = slot.addr;
                        w.storage_len[k] = slot.len;
                    }
                }
            }
        }
        self.patch_uniforms(&block, dirty);
        self.replay(false);
        let result = self.bind_patch(block, false, ptr::null_mut());
        self.update_slots();
        result
    }

    fn geometry_buffer(
        &self,
        b: &Binding,
        block: &Block,
        lengths: &mut *mut u32,
        generation: u64,
    ) -> Result<Option<u64>, ()> {
        let reg = usize::from(b.reg);
        let write = b.kind == SBUFP && writable(b, self.i.ro);
        let uniform = b.kind == UBOP;
        let g = self.g;
        let u = if reg < 16 {
            unsafe {
                if uniform {
                    if (*g.ubo_slots)[self.st][reg] <= self.cache().uniform {
                        return Ok(None);
                    }
                    Some(&(*g.ubo)[self.st][reg])
                } else {
                    if !write && (*g.ssbo_slots)[self.st][reg] <= self.cache().args {
                        return Ok(None);
                    }
                    Some(&(*g.ssbo)[self.st][reg])
                }
            }
        } else {
            None
        };
        if self.i.lengths != 0
            && self.flags().skipped_lengths == 0
            && !self.cache().lengths.is_null()
            && b.sbx != 0
            && lengths.is_null()
        {
            *lengths = self.copy_lengths(block, self.flags().length_slot);
        }
        let Some(slot) = u.filter(|u| u.addr != 0 && (u.size != 0 || !uniform)) else {
            let gpu = unsafe { feo_m5_ab_zero() };
            unsafe {
                block.slot(b.aid).write(gpu);
            }
            record_length(*lengths, b, Mapping::default());
            unsafe {
                feo_m5_ab_note(self.i.shader, b, u.map_or(ptr::null(), ptr::from_ref), 0);
            }
            if self.flags().skipped_lengths != 0 && self.live_lengths() {
                return Err(());
            }
            return Ok(Some(gpu));
        };
        let mode = if uniform {
            Lookup::Direct
        } else {
            Lookup::Geometry
        };
        let mapping = self.first_buffer(b, slot, generation, mode);
        let room = mapping.map_or(0, Mapping::room);
        unsafe {
            feo_m5_ab_note(self.i.shader, b, slot, room);
            if (self.flags().skipped_lengths != 0 && self.live_lengths())
                || (slot.size != 0
                    && feo_m5_ab_sparse(*lengths, b, slot.addr, slot.size, room) != 0)
            {
                return Err(());
            }
        }
        if let Some(m) = mapping {
            record_length(*lengths, b, m);
            if write {
                let len = if slot.size != 0 {
                    slot.size
                } else {
                    unsafe { feo_m5_ab_room(m.buffer, m.offset) }
                };
                unsafe {
                    feo_m5_ab_note_write(slot.addr, len.min(room));
                }
            }
            Ok(Some(m.gpu))
        } else {
            record_length(*lengths, b, Mapping::default());
            Ok(Some(unsafe { feo_m5_ab_zero() }))
        }
    }
    fn geometry(&self, bytes: usize) -> ResultKind {
        let block = Block::copy(self.cache().block.cpu, bytes);
        let generation = unsafe { feo_m5_ab_gen() };
        let sizes = unsafe {
            self.cache().size_gen != (*self.g.sizes)[self.st]
                || self.cache().size_epoch != *self.g.arena
        };
        if self.plans().geo_count == 0 {
            unsafe {
                feo_m5_ab_geometry(self.i.shader);
            }
        }
        let p = self.plans();
        let count = if p.geo_count == NONE {
            self.bindings.len()
        } else {
            usize::from(p.geo_count - 1)
        };
        let mut lengths = ptr::null_mut();
        for j in 0..count {
            let b = if p.geo_count == NONE {
                &self.bindings[j]
            } else {
                self.binding(p.geo[j])
            };
            let reg = usize::from(b.reg);
            let value = match b.kind {
                CBUF => {
                    if reg < 16
                        && unsafe { (*self.g.ubo_slots)[self.st][reg] <= self.cache().uniform }
                    {
                        continue;
                    }
                    unsafe { feo_m5_ab_cb(self.i, b, generation) }
                }
                CBSIZE if sizes => unsafe { feo_m5_ab_cb(self.i, ptr::null(), generation) },
                GEOMETRY => unsafe { (*self.g.geometry)[reg] },
                SBUFP | UBOP => match self.geometry_buffer(b, &block, &mut lengths, generation) {
                    Err(()) => return ResultKind::Miss,
                    Ok(Some(gpu)) => gpu,
                    Ok(None) => continue,
                },
                _ => continue,
            };
            if b.kind == GEOMETRY
                && self.st == 2
                && matches!(reg, 0..=2 | 4)
                && unsafe { *self.g.mesh != 0 }
            {
                unsafe {
                    block.slot(b.aid).write(value);
                }
            } else {
                block.address(b.aid, value);
            }
        }
        let result = self.bind_patch(block, true, lengths);
        unsafe {
            let c = &mut *self.i.cache;
            c.args = (*self.g.args)[self.st];
            c.bind = (*self.g.bind)[self.st];
            c.storage = (*self.g.storage)[self.st];
        }
        result
    }
}

impl Encoder<'_> {
    fn live(&self) -> bool {
        let c = self.cache();
        let f = self.flags();
        let g = self.g;
        if c.block.buffer.is_null() || f.overflow != 0 {
            return false;
        }
        unsafe {
            if f.skipped_lengths != 0
                && (*g.keep_lengths != 0 || self.i.stage == RT || self.live_lengths())
            {
                return false;
            }
            let queue_ok = f.used_queue == 0 || c.handle_gen == *g.handles;
            if self.i.stage == COMPUTE {
                return c.epoch == *g.arena
                    && c.snapshot == *g.snapshot
                    && self.i.driver == 0
                    && queue_ok;
            }
            if c.pass == *g.pass {
                return true;
            }
            if c.epoch != *g.arena
                || c.snapshot != *g.snapshot
                || (f.global_slot != NONE && c.command != *g.command)
            {
                return false;
            }
            if self.i.driver != 0
                && (self.i.mesh_kind != 0 || (self.st == 1 && f.samples != (*g.samples as u8)))
            {
                return false;
            }
            self.i.handles == 0 && !self.checked() && *g.feedback == 0 && *g.rebind == 0 && queue_ok
        }
    }
    fn mesh_ok(&self) -> bool {
        if self.i.driver == 0
            || !matches!(self.st, 3 | 4)
            || self.i.mesh_kind == 0
            || unsafe { feo_m5_ab_ounce() == 0 }
        {
            return true;
        }
        let c = self.cache();
        unsafe {
            if self.i.mesh_kind == 2 && !(*self.g.mesh_cpu).is_null() {
                c.mesh_c0 != 0 && c.mesh_c0 == *self.g.mesh_gpu
            } else {
                c.mesh_c0 == 0 && *self.i.dimensions == *self.g.mesh_dim
            }
        }
    }
    fn push_dirty(&self) -> bool {
        unsafe {
            let f = &mut *self.i.flags;
            if f.uses_push == 0 {
                f.uses_push = if feo_buffer_uses_push(self.i.bindings, self.i.nb) != 0 {
                    2
                } else {
                    1
                };
            }
            f.uses_push == 2 && self.cache().push != (*self.g.push)[self.compute()]
        }
    }
    fn pool_dirty(&self) -> bool {
        (self.i.pool != 0 || self.i.handles != 0) && self.cache().pool != unsafe { *self.g.pool }
    }
    fn sparse_ok(&self) -> bool {
        self.cache().sparse_epoch == 0 || self.cache().sparse_epoch == unsafe { *self.g.sparse }
    }
    fn tracing(&self) -> bool {
        unsafe { feo_m5_ab_report() != 0 || *self.g.watch != 0 }
    }
    fn slow(&self, result: ResultKind, bytes: usize, render: bool) -> i32 {
        match result {
            ResultKind::Bound => 1,
            ResultKind::EncoderChanged => 0,
            ResultKind::Miss => self.record(bytes, render),
        }
    }
    // Normal draws can skip discovery. Keep a failed incremental update
    // distinct from "not eligible": the latter still needs full routing,
    // including a second dirty sync if a registration changed meanwhile.
    fn fast(&self) -> Option<i32> {
        if self.i.stage == RT || self.i.discover != 0 || self.tracing() {
            return None;
        }
        unsafe {
            feo_m5_ab_sync(self.i, 0);
        }
        if !self.live() || !self.sparse_ok() || !self.mesh_ok() {
            return None;
        }
        let instance = self.instance_dirty();
        let pool = self.pool_dirty();
        let push = self.push_dirty();
        let clean = self.cache().bind == unsafe { (*self.g.bind)[self.st] };
        let geo = unsafe { *self.g.geo_only != 0 };
        let result = if !push && clean {
            if !pool {
                if !instance && self.cache().uniform == unsafe { (*self.g.uniform)[self.st] } {
                    self.reuse()
                } else if !geo && self.uniform_only() {
                    self.patch_cb()
                } else {
                    return None;
                }
            } else if !instance && !geo && self.uniform_only() && self.pool_allowed() {
                self.patch_pool(self.render())
            } else {
                return None;
            }
        } else if push && clean && !pool && !geo && self.push_allowed() {
            self.patch_push()
        } else if !push
            && !pool
            && !instance
            && !geo
            && self.cache().other == unsafe { (*self.g.other)[self.st] }
            && self.slots_allowed()
        {
            self.patch_slots(self.render())
        } else {
            return None;
        };
        Some(match result {
            ResultKind::Bound => 1,
            ResultKind::EncoderChanged => 0,
            ResultKind::Miss => self.slow(
                result,
                unsafe { feo_m5_ab_length(self.i.shader) },
                self.render(),
            ),
        })
    }
    fn full(&self) -> i32 {
        let render = self.render();
        unsafe {
            feo_m5_ab_sync(self.i, self.i.discover.into());
        }
        let live_no_push = !self.tracing()
            && self.live()
            && self.i.stage != RT
            && !self.instance_dirty()
            && self.mesh_ok()
            && self.sparse_ok();
        let push = self.push_dirty();
        let live = live_no_push && !push;
        let clean = self.cache().bind == unsafe { (*self.g.bind)[self.st] };
        let pool = self.pool_dirty();
        let geo = unsafe { *self.g.geo_only != 0 };
        let reusable = live && clean && !pool;
        if reusable && self.cache().uniform == unsafe { (*self.g.uniform)[self.st] } {
            self.reuse();
            return 1;
        }
        if live_no_push
            && push
            && clean
            && !pool
            && !geo
            && self.push_allowed()
            && self.patch_push() == ResultKind::Bound
        {
            return 1;
        }
        let bytes = unsafe { feo_m5_ab_length(self.i.shader) };
        if geo
            && self.cache().sparse_epoch == 0
            && (self.i.lengths == 0 || self.cache().sparse_gen == unsafe { *self.g.sparse_gen })
            && !self.checked()
            && !self.cache().block.buffer.is_null()
            && !self.tracing()
            && self.cache().pass == unsafe { *self.g.pass }
            && !(self.i.driver != 0 && unsafe { *self.i.instance != *self.g.instance })
            && self.mesh_ok()
            && !self.pool_dirty()
        {
            return self.slow(self.geometry(bytes), bytes, render);
        }
        let result = if live && clean && pool && !geo && self.uniform_only() && self.pool_allowed()
        {
            self.patch_pool(render)
        } else if reusable && self.uniform_only() {
            self.patch_cb()
        } else if live
            && !clean
            && !pool
            && !geo
            && self.cache().other == unsafe { (*self.g.other)[self.st] }
            && self.slots_allowed()
        {
            self.patch_slots(render)
        } else {
            ResultKind::Miss
        };
        self.slow(result, bytes, render)
    }
}

// The bridge checks the stage and leaves zero-binding calls out entirely.
// Reflection and index arrays retain their validated dimensions until return.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m5_ab_encode(g: &Clocks, i: &Input, fast: i32) -> i32 {
    let encoder = Encoder {
        g,
        i,
        st: i.stage as usize,
        bindings: unsafe { slice::from_raw_parts(i.bindings, i.nb as usize) },
    };
    if fast != 0
        && let Some(result) = encoder.fast()
    {
        return result;
    }
    encoder.full()
}

// Complete encoding shares the same mapping, cache, and arena contracts
// with the patch paths. An unbounded storage buffer and an unbound uniform
// buffer both have a size of zero, but only the former performs a lookup.
const SUPPORT: u8 = 7;
const C1: u8 = 8;
const DRIVER0: u8 = 9;
const DRIVER2: u8 = 10;
const SBUFU: u8 = 16;
const BORDER: u8 = 26;
const PUSH: u8 = 27;
const GLOBAL: u8 = 28;
const GLOBAL_LOG: u8 = 29;
const SBUFQ: u8 = 33;
const BIAS: u8 = 34;
const LENGTHS: u8 = 35;
const RT_SCENE: u8 = 36;
const RT_VFT: u8 = 42;
const ACCELERATION: u8 = 46;

#[repr(C)]
struct RayArguments {
    resources: [u64; 7],
    images: [u8; 8],
}

#[repr(C)]
#[derive(Default)]
struct LocalUniforms {
    base: [*const u8; 16],
    sizes: [u64; 16],
    probed: u16,
}

#[repr(C)]
struct Samples {
    slots: *mut u64,
    uniforms: *mut LocalUniforms,
    bias: *mut u32,
    mask: *mut u32,
    colors: *mut [f32; 4],
    image_class: *const u8,
    addresses: *mut u64,
    lengths: *mut u64,
    count: *mut i32,
    overflow: *mut i32,
    trace: i32,
    rect: i32,
    border: i32,
}

const _: () = {
    assert!(size_of::<RayArguments>() == 64);
    assert!(size_of::<LocalUniforms>() == 264);
    assert!(size_of::<Samples>() == 96);
};

unsafe extern "C-unwind" {
    fn feo_m5_sample(sh: Object, stage: i32, binding: &Binding, samples: &mut Samples) -> i32;
}

unsafe extern "C" {
    fn feo_buffer_needs_lock(b: *const Binding, count: i32) -> i32;
    fn feo_m5_ab_trace(i: &Input) -> i32;
    fn feo_m5_ab_trace_cb(i: &Input, reg: i32);
    fn feo_m5_ab_trace_slot(
        i: &Input,
        b: &Binding,
        addr: u64,
        size: u64,
        hit: i32,
        room: u64,
        sparse: u64,
    );
    fn feo_m5_ab_invalid(kind: i32);
    fn feo_m5_ab_as(stage: i32, reg: i32) -> u64;
    fn feo_m5_ab_fits() -> i32;
    fn feo_m5_ab_ubo(local: &mut LocalUniforms, stage: i32, b: &Binding) -> u64;
    fn feo_m5_ab_unmapped(shader: Object, off: u16, addr: u64);
    fn feo_m5_ab_partial(addr: u64, size: u64, covered: u64);
    fn feo_m5_ab_queue(shader: Object, addr: u64, size: u64, mapping: &mut Mapping) -> i32;
    fn feo_m5_ab_check(shader: Object, reg: i32, resource: Object);
    fn feo_m5_ab_new_map() -> Object;
    fn feo_m5_ab_map(map: Object, log: i32) -> u64;
    fn feo_m5_ab_release(map: Object);
    fn feo_m5_ab_end(i: &Input, slots: *mut u64, len: usize, global: i32, log: i32);
    fn feo_m5_ab_builtin(i: &Input, kind: i32, out: *mut Object) -> u64;
    fn feo_m5_ab_fill(cpu: *mut u8, stage: i32, mesh: i32, samples: u32, indirect: i32);
    fn feo_m5_ab_dispatch(buffer: Object, off: usize);
}

#[derive(Default)]
struct RawMap(Object);
impl Drop for RawMap {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                feo_m5_ab_release(self.0);
            }
        }
    }
}

#[derive(Default)]
struct Recording {
    block: Block,
    bias: Block,
    lengths: Block,
    driver_cpu: *mut u8,
    skipped: bool,
    uses_snapshot: bool,
    sparse: bool,
    sparse_epoch: u64,
    generation: u64,
    writes: Writes,
    count: i32,
    storage_count: usize,
    overflow: i32,
    uniforms: LocalUniforms,
    trace: i32,
}

impl Recording {
    fn remember_storage(&mut self, b: &Binding, addr: u64, len: u64, sparse: bool) {
        if sparse || self.storage_count == 8 {
            self.overflow = 1;
            return;
        }
        let index = self.storage_count;
        self.writes.storage_reg[index] = b.reg as u8;
        self.writes.storage_addr[index] = addr;
        self.writes.storage_len[index] = len;
        self.storage_count += 1;
    }
    fn remember_write(&mut self, addr: u64, len: u64) {
        if self.count == 8 {
            self.overflow = 1;
            return;
        }
        self.writes.addresses[self.count as usize] = addr;
        self.writes.lengths[self.count as usize] = len;
        self.count += 1;
    }
}

fn handle_addr(value: u64) -> u64 {
    if value >> 45 != 0 {
        (value & ((1u64 << 45) - 1)) << 4
    } else {
        value
    }
}

impl Block {
    fn allocate(bytes: usize) -> Self {
        unsafe {
            let block = feo_m5_ab_arena(bytes);
            block.cpu.write_bytes(0, bytes);
            block
        }
    }
}

impl Encoder<'_> {
    fn builtin(&self, kind: u8) -> Block {
        let mut block = Block::default();
        block.gpu = unsafe { feo_m5_ab_builtin(self.i, kind.into(), &mut block.buffer) };
        block
    }
    fn check_resource(&self, b: &Binding, buffer: Object) {
        if self.checked() {
            unsafe {
                feo_m5_ab_check(self.i.shader, b.reg.into(), buffer);
            }
        }
    }
    fn write_resource(&self, record: &Recording, b: &Binding, resource: Block) {
        unsafe {
            record.block.slot(b.aid).write(resource.gpu);
        }
        self.check_resource(b, resource.buffer);
    }
    fn storage_resource(&self, r: &Recording, b: &Binding, mapped: Option<Mapping>) {
        let resource = if let Some(m) = mapped {
            Block {
                buffer: m.buffer,
                gpu: m.gpu,
                ..Block::default()
            }
        } else {
            self.builtin(SBUFP)
        };
        self.write_resource(r, b, resource);
        record_length(r.lengths.cpu.cast(), b, mapped.unwrap_or_default());
    }
    fn storage(&self, r: &mut Recording, b: &Binding) {
        let reg = usize::from(b.reg);
        let u = unsafe {
            if b.kind == UBOP {
                (*self.g.ubo)[self.st].get(reg)
            } else {
                (*self.g.ssbo)[self.st].get(reg)
            }
        };
        let slot = u.filter(|u| u.addr != 0 && (u.size != 0 || b.kind == SBUFP));
        let mapped = slot.and_then(|v| self.first_buffer(b, v, r.generation, Lookup::Buffer));
        let room = mapped.map_or(0, Mapping::room);
        let addr = u.map_or(0, |u| u.addr);
        let size = u.map_or(0, |u| u.size);
        unsafe {
            feo_m5_ab_note(self.i.shader, b, u.map_or(ptr::null(), ptr::from_ref), room);
        }
        let sparse = if size != 0 {
            unsafe { feo_m5_ab_sparse(r.lengths.cpu.cast(), b, addr, size, room) }
        } else {
            0
        };
        r.sparse |= sparse != 0;
        let write = b.kind == SBUFP && writable(b, self.i.ro);
        let mut snapshot = Mapping::default();
        let binding = if mapped.is_some()
            && self.i.stage == COMPUTE
            && b.kind == SBUFP
            && sparse == 0
            && !write
            && (1..=131072).contains(&size)
            && unsafe { feo_m5_ab_queue(self.i.shader, addr, size, &mut snapshot) != 0 }
        {
            r.uses_snapshot = true;
            Some(snapshot)
        } else {
            mapped
        };
        self.storage_resource(r, b, binding);
        if write {
            let len = if sparse != 0 {
                sparse
            } else if let Some(m) = mapped {
                let requested = if size != 0 {
                    size
                } else {
                    unsafe { feo_m5_ab_room(m.buffer, m.offset) }
                };
                requested.min(room)
            } else {
                0
            };
            if mapped.is_some() || sparse != 0 {
                unsafe {
                    feo_m5_ab_note_write(addr, len);
                }
            }
            r.remember_storage(b, if mapped.is_some() { addr } else { 0 }, len, sparse != 0);
        }
        if r.trace != 0 {
            unsafe {
                feo_m5_ab_trace_slot(
                    self.i,
                    b,
                    addr,
                    size,
                    i32::from(mapped.is_some()),
                    room,
                    sparse,
                );
            }
        }
    }
    fn storage_handle(&self, r: &mut Recording, b: &Binding) {
        let (addr, mode) = if b.kind == SBUFQ {
            (
                push_addr(unsafe { &(*self.g.constants)[self.compute()] }, b.off),
                Lookup::Pushed,
            )
        } else {
            (
                handle_addr(unsafe { feo_m5_ab_ubo(&mut r.uniforms, self.i.stage, b) }),
                Lookup::Uniform,
            )
        };
        let mapped = self.lookup(b, addr, 0, r.generation, mode);
        unsafe {
            feo_m5_ab_note_addr(
                self.i.shader,
                b,
                addr,
                i32::from(mapped.is_some()),
                mapped.map_or(0, |m| m.whole),
            );
        }
        if let Some(m) = mapped {
            self.write_resource(
                r,
                b,
                Block {
                    buffer: m.buffer,
                    gpu: m.gpu,
                    ..Block::default()
                },
            );
            if b.rw != 0 {
                unsafe {
                    let previous = *self.g.read_gen;
                    feo_m5_ab_note_write(addr, m.room());
                    if *self.g.read_gen != previous {
                        r.uniforms.probed = 0;
                    }
                }
                r.remember_write(addr, m.room());
            }
            record_length(r.lengths.cpu.cast(), b, m);
        } else {
            self.storage_resource(r, b, None);
            if b.kind == SBUFQ {
                unsafe {
                    feo_m5_ab_unmapped(self.i.shader, b.off, addr);
                }
            }
        }
        if r.trace != 0 {
            unsafe {
                feo_m5_ab_trace_slot(self.i, b, addr, 0, i32::from(mapped.is_some()), 0, 0);
            }
        }
    }
    fn record_driver(&self, r: &mut Recording, b: &Binding) {
        let resource = if (b.kind == DRIVER2 && self.i.driver2 == 0)
            || (b.kind == DRIVER0 && self.i.driver == 0)
        {
            self.builtin(0)
        } else if b.kind == DRIVER2 {
            self.driver2()
        } else if self.i.stage != COMPUTE && self.i.mesh_kind == 0 {
            let block = self.driver0();
            r.driver_cpu = block.cpu;
            block
        } else {
            unsafe {
                let indirect = self.i.mesh_kind == 2 && !(*self.g.mesh_cpu).is_null();
                let block = if indirect {
                    Block {
                        buffer: *self.g.mesh_buffer,
                        cpu: *self.g.mesh_cpu,
                        gpu: *self.g.mesh_gpu,
                        off: 0,
                    }
                } else {
                    feo_m5_ab_arena(0xa00)
                };
                feo_m5_ab_fill(
                    block.cpu,
                    self.i.stage,
                    self.i.mesh_kind.into(),
                    *self.g.samples,
                    i32::from(indirect),
                );
                if self.i.stage == COMPUTE {
                    feo_m5_ab_dispatch(block.buffer, block.off + 0x200);
                }
                block
            }
        };
        self.write_resource(r, b, resource);
    }
    fn finish(&self, r: &Recording) {
        let g = self.g;
        unsafe {
            feo_m5_ab_bind(self.i, &r.block);
            self.update_slots();
            let c = &mut *self.i.cache;
            let f = &mut *self.i.flags;
            c.block = r.block;
            c.pass = *g.pass;
            c.epoch = *g.arena;
            c.snapshot = *g.snapshot;
            c.command = *g.command;
            c.push = (*g.push)[self.compute()];
            *self.i.instance = *g.instance;
            c.pool = *g.pool;
            c.other = (*g.other)[self.st];
            f.samples = *g.samples as u8;
            c.size_gen = (*g.sizes)[self.st];
            c.size_epoch = *g.arena;
            c.mesh_c0 = if self.i.driver != 0
                && self.i.mesh_kind == 2
                && !(*g.mesh_cpu).is_null()
                && feo_m5_ab_ounce() != 0
            {
                *g.mesh_gpu
            } else {
                0
            };
            *self.i.dimensions = *g.mesh_dim;
            c.lengths = r.lengths.cpu.cast();
            c.length_epoch = if c.lengths.is_null() { 0 } else { *g.arena };
            f.skipped_lengths = r.skipped.into();
            c.sparse_epoch = if r.sparse { r.sparse_epoch } else { 0 };
            c.sparse_gen = *g.sparse_gen;
            f.used_queue = r.uses_snapshot.into();
            f.write_count = 0;
            f.storage_writes = 0;
            f.overflow = r.overflow as u8;
            if r.count != 0 || r.storage_count != 0 {
                if let Some(w) = feo_m5_ab_writes(self.i.shader).as_mut() {
                    let n = r.count as usize;
                    let p = r.storage_count;
                    w.addresses[..n].copy_from_slice(&r.writes.addresses[..n]);
                    w.lengths[..n].copy_from_slice(&r.writes.lengths[..n]);
                    w.storage_reg[..p].copy_from_slice(&r.writes.storage_reg[..p]);
                    w.storage_addr[..p].copy_from_slice(&r.writes.storage_addr[..p]);
                    w.storage_len[..p].copy_from_slice(&r.writes.storage_len[..p]);
                    f.write_count = n as u8;
                    f.storage_writes = p as u8;
                } else {
                    f.overflow = 1;
                }
            }
            (*self.i.cache).driver_cpu = r.driver_cpu;
            (*self.i.cache).driver_epoch = if r.driver_cpu.is_null() { 0 } else { *g.arena };
            (*self.i.cache).handle_gen = *g.handles;
            (*self.i.cache).handle_pool = r.generation;
            (*g.wrote)[self.st] = *g.seq;
            *g.encodes = (*g.encodes).wrapping_add(1);
        }
    }
    fn begin(&self, bytes: usize) -> Recording {
        let block = Block::allocate(bytes);
        let trace = unsafe { feo_m5_ab_trace(self.i) };
        let bias = if self.i.bias_count != 0 {
            Block::allocate(usize::from(self.i.bias_count) * 4)
        } else {
            Block::default()
        };
        let skipped = unsafe {
            *self.g.keep_lengths == 0
                && self.i.stage != RT
                && self.i.lengths != 0
                && self.i.lengths_fit != 0
                && feo_m5_ab_fits() != 0
                && !self.live_lengths()
        };
        let lengths = if self.i.lengths != 0 && !skipped {
            Block::allocate(LENGTH_BYTES)
        } else {
            Block::default()
        };
        Recording {
            block,
            bias,
            lengths,
            skipped,
            trace,
            sparse_epoch: unsafe { *self.g.sparse },
            generation: unsafe { feo_m5_ab_gen() },
            ..Recording::default()
        }
    }
    fn need_lock(&self) -> bool {
        unsafe {
            let f = &mut *self.i.flags;
            if f.lock == 0 {
                f.lock = if feo_buffer_needs_lock(self.i.bindings, self.i.nb) != 0 {
                    1
                } else {
                    2
                };
            }
            f.lock == 1
        }
    }

    #[inline(never)]
    fn record(&self, bytes: usize, render: bool) -> i32 {
        let i = self.i;
        let mut r = self.begin(bytes);
        let mut raw = RawMap::default();
        let mut global = -1;
        let mut logged = false;
        let mut mask = 0u32;
        let mut colors = [[0.0f32; 4]; 32];
        let rt = unsafe { i.rt.cast::<RayArguments>().as_ref() };
        let rect = unsafe { (*self.g.rect).load(Ordering::Relaxed) };
        let border = i32::from(unsafe {
            (*self.g.border).load(Ordering::Relaxed) != 0 || feo_m5_ab_border() != 0
        });
        let lock = self.need_lock().then(RegistrationLock::acquire);
        for b in self.bindings {
            let slot = r.block.slot(b.aid);
            match b.kind {
                RT_SCENE..=RT_VFT => {
                    let Some(rt) = rt.filter(|_| i.stage == RT) else {
                        unsafe {
                            feo_m5_ab_invalid(b.kind.into());
                        }
                        return 0;
                    };
                    unsafe {
                        slot.write(rt.resources[usize::from(b.kind - RT_SCENE)]);
                    }
                }
                ACCELERATION => unsafe {
                    slot.write(feo_m5_ab_as(i.stage, b.reg.into()));
                },
                GEOMETRY => unsafe {
                    slot.write((*self.g.geometry)[usize::from(b.reg)]);
                },
                CBUF => unsafe {
                    slot.write(feo_m5_ab_cb(i, b, r.generation));
                    if r.trace != 0 && b.reg < 16 {
                        feo_m5_ab_trace_cb(i, b.reg.into());
                    }
                },
                SBUFP | UBOP => self.storage(&mut r, b),
                SBUFU | SBUFQ => self.storage_handle(&mut r, b),
                C1 | SUPPORT => self.write_resource(&r, b, self.builtin(b.kind)),
                PUSH => self.write_resource(&r, b, self.push_block()),
                GLOBAL | GLOBAL_LOG => unsafe {
                    if raw.0.is_null() {
                        raw.0 = feo_m5_ab_new_map();
                    }
                    slot.write(feo_m5_ab_map(raw.0, i32::from(b.kind == GLOBAL_LOG)));
                    if b.kind == GLOBAL {
                        global = b.aid.into();
                        if r.trace != 0 {
                            feo_m5_ab_trace_slot(i, b, 0, 0, 0, 0, 0);
                        }
                    } else {
                        logged = true;
                    }
                },
                CBSIZE => unsafe {
                    slot.write(feo_m5_ab_cb(i, b, r.generation));
                },
                BIAS => self.write_resource(&r, b, r.bias),
                LENGTHS => self.write_resource(
                    &r,
                    b,
                    if r.skipped {
                        self.builtin(0)
                    } else {
                        r.lengths
                    },
                ),
                DRIVER0 | DRIVER2 => self.record_driver(&mut r, b),
                BORDER => {}
                _ => unsafe {
                    // Reborrow on each dispatch: interleaved storage bindings
                    // also update the local uniform and write-range caches.
                    let mut sampled = Samples {
                        slots: r.block.cpu.cast(),
                        uniforms: &mut r.uniforms,
                        bias: r.bias.cpu.cast(),
                        mask: &mut mask,
                        colors: colors.as_mut_ptr(),
                        image_class: rt.map_or(ptr::null(), |rt| rt.images.as_ptr()),
                        addresses: r.writes.addresses.as_mut_ptr(),
                        lengths: r.writes.lengths.as_mut_ptr(),
                        count: &mut r.count,
                        overflow: &mut r.overflow,
                        trace: r.trace,
                        rect,
                        border,
                    };
                    if feo_m5_sample(i.shader, i.stage, b, &mut sampled) == 0 {
                        feo_m5_ab_invalid(b.kind.into());
                    }
                },
            }
        }
        if i.border != 0 {
            let b = self.binding(i.border - 1);
            let block = if mask == 0 {
                self.builtin(0)
            } else {
                let count = (32 - mask.leading_zeros()) as usize;
                unsafe {
                    let block = feo_m5_ab_arena(16 + count * 16);
                    block.cpu.write_bytes(0, 16);
                    block.cpu.cast::<u32>().write(mask);
                    ptr::copy_nonoverlapping(colors.as_ptr(), block.cpu.add(16).cast(), count);
                    block
                }
            };
            unsafe {
                r.block.slot(b.aid).write(block.gpu);
            }
            if self.checked() {
                unsafe {
                    feo_m5_ab_check(i.shader, 0, block.buffer);
                }
            }
            if r.trace != 0 && mask != 0 {
                unsafe {
                    feo_m5_ab_trace_slot(i, b, mask.into(), 0, 0, 0, 0);
                }
            }
        }
        drop(lock);
        // Discovering a non-fitting binding turns length checks on for the
        // shader. Retry with a table before publishing any cache fields.
        if r.skipped && self.live_lengths() {
            return self.record(bytes, render);
        }
        if render && !self.render() {
            return 0;
        }
        unsafe {
            feo_m5_ab_end(i, r.block.cpu.cast(), bytes, global, i32::from(logged));
        }
        self.finish(&r);
        1
    }
}

#[repr(C)]
struct PushCache {
    epoch: u64,
    generation: u64,
    gpu: u64,
    buffer: Object,
}
#[repr(C)]
struct Driver0Cache {
    epoch: u64,
    storage: u64,
    acceleration: u64,
    gpu: u64,
    instance: u32,
    samples: u32,
    cpu: *mut u8,
    buffer: Object,
}
#[repr(C)]
struct Driver2Cache {
    epoch: u64,
    textures: u64,
    samplers: u64,
    images: u64,
    gpu: u64,
    tex_base: i32,
    samp_base: i32,
    buffer: Object,
}

const _: () = {
    assert!(size_of::<PushCache>() == 32);
    assert!(size_of::<Driver0Cache>() == 56);
    assert!(size_of::<Driver2Cache>() == 56);
};

unsafe extern "C" {
    fn feo_buffer_handles(
        dst: *mut u8,
        tex: *const u64,
        images: *const u64,
        samplers: *const u64,
        tex_base: i32,
        samp_base: i32,
        dynamic: i32,
        pool: i32,
    );
}

// Push and driver blocks are borrowed from one submission arena. Keep
// graphics and compute pushes separate, and partition the C2 cache by
// dynamic-index and pool-relative ABI to avoid repeated 300-handle walks.
impl Encoder<'_> {
    fn push_block(&self) -> Block {
        let g = self.g;
        let group = self.compute();
        unsafe {
            let cache = &mut (*g.push_cache)[group];
            if cache.epoch == *g.arena && cache.generation == (*g.push)[group] && cache.gpu != 0 {
                return Block {
                    buffer: cache.buffer,
                    gpu: cache.gpu,
                    ..Block::default()
                };
            }
            let bytes = &(*g.constants)[group];
            let block = Block::copy(bytes.as_ptr(), bytes.len());
            *cache = PushCache {
                epoch: *g.arena,
                generation: (*g.push)[group],
                buffer: block.buffer,
                gpu: block.gpu,
            };
            block
        }
    }
    fn driver0(&self) -> Block {
        let g = self.g;
        let st = self.st;
        unsafe {
            let cache = &mut (*g.driver0_cache)[st];
            let samples = if st == 1 { *g.samples } else { 0 };
            if cache.epoch == *g.arena
                && cache.storage == (*g.storage)[st]
                && cache.acceleration == (*g.acceleration)[st]
                && cache.instance == *g.instance
                && cache.samples == samples
                && cache.gpu != 0
            {
                return Block {
                    buffer: cache.buffer,
                    gpu: cache.gpu,
                    cpu: cache.cpu,
                    off: 0,
                };
            }
            let block = feo_m5_ab_arena(0xa00);
            feo_m5_ab_fill(block.cpu, self.i.stage, 0, samples, 0);
            *cache = Driver0Cache {
                epoch: *g.arena,
                storage: (*g.storage)[st],
                acceleration: (*g.acceleration)[st],
                instance: *g.instance,
                samples,
                gpu: block.gpu,
                cpu: block.cpu,
                buffer: block.buffer,
            };
            block
        }
    }
    fn driver2(&self) -> Block {
        let g = self.g;
        let st = self.st;
        unsafe {
            let cache = &mut (*g.driver2_cache)[st][usize::from(self.i.dynamic != 0)]
                [usize::from(self.i.pool != 0)];
            if cache.epoch == *g.arena
                && cache.textures == (*g.tex)[st]
                && cache.samplers == (*g.samp)[st]
                && cache.images == (*g.images)[st]
                && cache.tex_base == *g.tex_base
                && cache.samp_base == *g.samp_base
                && cache.gpu != 0
            {
                return Block {
                    buffer: cache.buffer,
                    gpu: cache.gpu,
                    ..Block::default()
                };
            }
            let block = feo_m5_ab_arena(0xa00);
            feo_buffer_handles(
                block.cpu,
                (*g.textures)[st].as_ptr(),
                (*g.image_handles)[st].as_ptr(),
                (*g.samplers)[st].as_ptr(),
                *g.tex_base,
                *g.samp_base,
                self.i.dynamic.into(),
                self.i.pool.into(),
            );
            *cache = Driver2Cache {
                epoch: *g.arena,
                textures: (*g.tex)[st],
                samplers: (*g.samp)[st],
                images: (*g.images)[st],
                tex_base: *g.tex_base,
                samp_base: *g.samp_base,
                gpu: block.gpu,
                buffer: block.buffer,
            };
            block
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn random(value: &mut u64) -> u64 {
        *value = value
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        *value
    }

    #[test]
    fn bounds_preserve_word_rounding_and_sparse_tail() {
        let mut seed = 0x381cefeb;
        for i in 0..2048 {
            let len = match i % 6 {
                0 => u64::MAX,
                1 => 0,
                2 => u64::from(u32::MAX) * 4 + 3,
                _ => random(&mut seed) & 0x3fff_ffff,
            };
            let off = match i % 5 {
                0 => len,
                1 => len.saturating_add(1),
                2 => len.saturating_sub(3),
                _ => random(&mut seed) & 0xffff_ffff,
            };
            let index = (i % 32 + 1) as u8;
            let mut table = [0xa551_1234; LENGTH_BYTES / 4];
            let mut expected = table;
            let binding = Binding {
                sbx: index,
                ..Binding::default()
            };
            record_length(
                table.as_mut_ptr(),
                &binding,
                Mapping {
                    offset: off,
                    len,
                    ..Mapping::default()
                },
            );
            let start = if off <= len { off / 4 } else { 0 };
            let end = start + len.saturating_sub(off) / 4;
            expected[2 * (index as usize - 1)] = u32::try_from(start).unwrap_or(u32::MAX);
            expected[2 * (index as usize - 1) + 1] = u32::try_from(end).unwrap_or(u32::MAX);
            assert_eq!(table, expected);
        }
    }

    #[test]
    fn uniform_dirty_mask_skips_unrelated_generations() {
        let mut seed = 0x5577e082;
        for round in 0..2048 {
            let mask = random(&mut seed) as u16;
            let clocks = core::array::from_fn(|_| random(&mut seed) % 91);
            let c = Cache {
                uniform: 45,
                size_epoch: 16,
                size_gen: 7,
                ..Cache::default()
            };
            let f = Flags {
                other: u8::from(round % 5 == 0),
                sizes: u8::from(round % 3 == 0),
                ..Flags::default()
            };
            let indexed = round % 11 != 0;
            let dirty = dirty_uniforms(&c, &f, indexed, mask, &clocks, 7, 16 + (round % 2));
            let mut expected = 0;
            for (reg, &generation) in clocks.iter().enumerate() {
                if mask & (1 << reg) != 0 && generation > 45 {
                    expected |= 1 << reg;
                }
            }
            if !indexed || f.other != 0 {
                expected = u32::MAX;
            }
            assert_eq!(dirty.registers, expected);
            assert_eq!(dirty.sizes, !indexed || (round % 3 == 0 && round % 2 != 0));
        }
    }

    #[test]
    fn packed_push_addresses_allow_unaligned_bytes_and_reject_partial_words() {
        let mut seed = 0x721e2f83;
        let mut bytes = [0u8; 2048];
        for offset in 0..=2056 {
            let value = if offset & 1 == 0 {
                random(&mut seed)
            } else {
                random(&mut seed) & ((1 << 45) - 1)
            };
            if offset + 8 <= bytes.len() {
                bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
            }
            let expected = if offset + 8 > bytes.len() {
                0
            } else if value < (1 << 45) {
                value
            } else {
                (value % (1 << 45)) * 16
            };
            assert_eq!(push_addr(&bytes, offset as u16), expected);
        }
    }

    #[test]
    fn paired_samplers_follow_texture_registrations() {
        let indices = [1, 2];
        for reg in 0..=255 {
            let bindings = [
                Binding {
                    kind: TEX,
                    reg,
                    ..Binding::default()
                },
                Binding {
                    kind: SAMP,
                    reg: reg % 128,
                    ptex: 1,
                    ..Binding::default()
                },
                Binding {
                    kind: 15,
                    reg: 451,
                    ptex: 1,
                    ..Binding::default()
                },
            ];
            let mut textures = [0; 256];
            let mut samplers = [0; 128];
            samplers[usize::from(reg % 128)] = 18;
            assert_eq!(
                sampler_mask(&bindings, &indices, Some((&samplers, 17)), None),
                1
            );
            assert_eq!(
                sampler_mask(
                    &bindings,
                    &indices,
                    Some((&samplers, 18)),
                    Some((&textures, 17))
                ),
                0
            );
            textures[usize::from(reg)] = 19;
            assert_eq!(
                sampler_mask(&bindings, &indices, None, Some((&textures, 17))),
                3
            );
        }
    }

    #[test]
    fn storage_replay_rejects_overflow_and_sparse_writes() {
        for i in 0..512 {
            let mut r = Recording::default();
            for j in 0..(i % 16) {
                let b = Binding {
                    reg: j,
                    ..Binding::default()
                };
                r.remember_storage(&b, 0x1_0000 + u64::from(j), 42, false);
                r.remember_write(u64::from(j), 42);
            }
            assert_eq!(r.storage_count, usize::from((i % 16).min(8)));
            assert_eq!(r.count as usize, r.storage_count);
            assert_eq!(r.overflow != 0, i % 16 > 8);
            let before = r.storage_count;
            r.remember_storage(&Binding::default(), 7, 0, true);
            assert_eq!(r.storage_count, before);
            assert_eq!(r.overflow, 1);
        }
    }
}
