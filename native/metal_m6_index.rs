// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Draw and dispatch dependencies on deferred uniform updates and render
//! target writebacks. Replay owns all mutable state. Only the texture and
//! sparse generations can change independently. Shader and texture pointers
//! are borrowed for a call, never retained by the scanner.

use core::{
    ffi::{c_char, c_void},
    mem::{MaybeUninit, offset_of},
    ptr, slice,
    sync::atomic::{AtomicU64, Ordering},
};

type Obj = *mut c_void;
type Opaque<const N: usize> = [MaybeUninit<u8>; N];
const CBUF: u8 = 1;
const TEX: u8 = 3;
const IMG: u8 = 4;
const TBUF: u8 = 5;
const SBUFP: u8 = 6;
const UBOP: u8 = 12;
const TEXU: u8 = 13;
const SAMPU: u8 = 14;
const SBUFU: u8 = 16;
const TEXD: u8 = 17;
const TEXA: u8 = 19;
const TEXP: u8 = 22;
const TEXH: u8 = 24;
const GMEM: u8 = 28;
const IMGU: u8 = 30;
const TBUFU: u8 = 31;
const SBUFQ: u8 = 33;
const IMGP: u8 = 43;
const IMGQ: u8 = 45;
const STAGES: usize = 7;
const SLOTS: usize = 16;
const UNIFORM_LIMIT: usize = 23;

#[repr(C)]
#[derive(Clone, Copy)]
struct Draw {
    prim: i32,
    first: i32,
    count: i32,
    instances: i32,
    base_instance: i32,
    indirect: u64,
    count_buffer: u64,
    tail: Opaque<8>,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Indexed {
    prim: i32,
    kind: i32,
    count: i32,
    base: i32,
    base_instance: i32,
    instances: i32,
    ibuf: u64,
    indirect: u64,
    count_buffer: u64,
    tail: Opaque<8>,
}

impl Indexed {
    fn byte_count(&self) -> u64 {
        // Unknown index types must conservatively cover the full 32-bit input.
        (self.count.max(0) as u64) << (self.kind as u32).min(2)
    }
}

#[repr(C)]
struct Texture {
    head: Opaque<48>,
    size: u64,
    layout: Opaque<32>,
    address: u64,
    owner: Opaque<24>,
    serial: u64,
}

#[repr(C)]
struct Binding {
    kind: u8,
    write: u8,
    texture_type: u8,
    pixel: u8,
    reg: u16,
    aid: u16,
    offset: u16,
    n: u16,
    sampler_offset: u16,
    sampler_reg: u8,
    fetch_1d: u8,
    atomic: u8,
    tail: Opaque<11>,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Range {
    address: u64,
    size: u64,
}

#[repr(C)]
struct Buffer {
    slot: Opaque<8>,
    range: Range,
}

#[repr(C)]
struct State {
    ubo: *const [Buffer; SLOTS],
    ssbo: *const [Buffer; SLOTS],
    vertex: *const Range,
    args: *const u64,
    uniform: *const u64,
    deferred: *const u64,
    slot: *const [u64; SLOTS],
    pending: *const i32,
    alias: *const i32,
    sparse: *const u64,
    version: *const u64,
    hits: *const u64,
    lo: *const u64,
    hi: *const u64,
    v_version: *mut u64,
    v_sparse: *mut u64,
    refused: *mut u64,
    clean: *mut u16,
    vp: *const AtomicU64,
    feedback: *const AtomicU64,
    ready: *const u64,
    frame: *const AtomicU64,
    pass: *const u64,
}

#[repr(C)]
struct Reflection {
    bindings: *const Binding,
    extent: *const u32,
    count: i32,
    stage: i32,
    dynamic: i32,
    textures: *mut u64,
    registration: *mut u64,
    version: *mut u64,
    sparse: *mut u64,
    args: *mut u64,
    uniform: *mut u64,
    feedback: *mut u64,
    envelope: *mut u8,
    n: *mut u8,
    indices: *mut u8,
}

const _: () = {
    assert!(size_of::<Binding>() == 28 && offset_of!(Binding, atomic) == 16);
    assert!(size_of::<Texture>() == 128 && offset_of!(Texture, serial) == 120);
    assert!(size_of::<Draw>() == 48 && offset_of!(Draw, indirect) == 24);
    assert!(size_of::<Indexed>() == 56 && offset_of!(Indexed, ibuf) == 24);
    assert!(size_of::<Buffer>() == 24 && size_of::<Range>() == 16);
    assert!(size_of::<Reflection>() == 112 && size_of::<State>() == 184);
};

unsafe extern "C" {
    static feo_m6_i_state: State;
    fn feo_hz_wait(ready: u64);
    fn getenv(name: *const c_char) -> *mut c_char;
    fn dm_log(fmt: *const c_char, ...);
    fn mtl_pool_span(addr: u64, lo: *mut u64, hi: *mut u64) -> i32;
}
unsafe extern "C-unwind" {
    fn feo_m6_i_shader(pr: Obj, stage: i32) -> Obj;
    fn feo_m6_i_streams(s: Obj) -> u32;
    fn feo_m6_i_reflect(s: Obj) -> Reflection;
    fn feo_m6_i_list(s: Obj, tex: i32, list: *mut *const u8) -> i32;
    fn feo_m6_i_cbuf(s: Obj) -> i32;
    fn feo_m6_i_shadow(lo: u64, hi: u64, cpu: *mut *const u8) -> i32;
    fn feo_m6_i_wait();
    fn feo_m6_i_updates(lo: u64, hi: u64) -> i32;
    fn feo_m6_i_mirror(lo: u64, hi: u64) -> i32;
    fn feo_m6_i_overlap(texture: *const Texture, alias: i32) -> i32;
    fn feo_m6_i_hits(lo: u64, hi: u64) -> i32;
    fn feo_m6_i_alias(lo: u64, hi: u64) -> i32;
    fn feo_m6_i_covers(lo: u64, hi: u64) -> i32;
    fn feo_m6_i_fetch(slot: i32, stage: i32, b: *const Binding, t: *mut Texture) -> i32;
    fn feo_m6_i_address(slot: i32, b: *const Binding) -> u64;
    fn feo_m6_i_lock(enter: i32);
    fn feo_m6_i_buffer(st: i32, b: *const Binding, k: i32, range: *mut Range) -> i32;
}

fn state() -> &'static State {
    // The driver installs this immutable address table before any replay.
    unsafe { &feo_m6_i_state }
}

impl State {
    fn generation(&self) -> u64 {
        unsafe { (*self.vp).load(Ordering::Acquire) }
    }

    fn registration(&self) -> u64 {
        unsafe { (*self.feedback).load(Ordering::Acquire) }
    }

    fn envelope_valid(&self, generation: u64) -> bool {
        unsafe { *self.alias == 0 && *self.sparse == generation }
    }

    fn outside(&self, lo: u64, len: u64) -> bool {
        lo.checked_add(len)
            .is_some_and(|hi| unsafe { hi <= *self.lo || lo >= *self.hi })
    }

    fn buffer(&self, st: usize, reg: usize, storage: bool) -> Range {
        let table = if storage { self.ssbo } else { self.ubo };
        unsafe { (*table.add(st))[reg].range }
    }
}

fn update_hit(address: u64, size: u64) -> bool {
    address
        .checked_add(size)
        .is_none_or(|end| unsafe { feo_m6_i_updates(address, end) != 0 })
}

fn mirror_hit(address: u64, size: u64) -> bool {
    unsafe { feo_m6_i_mirror(address, address.wrapping_add(size)) != 0 }
}

// An address-only binding extends until the end of its pool. Query metadata
// without promoting chunks or opening an encoder. An unmapped pointer can't
// alias an update, but cannot prove a pending storage mirror unnecessary.
fn pointer_hit(address: u64, mirror: bool) -> bool {
    if address == 0 {
        return false;
    }
    let (mut lo, mut hi) = (0, 0);
    unsafe {
        if mtl_pool_span(address, &mut lo, &mut hi) == 0 || hi <= address {
            return mirror;
        }
        if mirror {
            feo_m6_i_mirror(address, hi) != 0
        } else {
            feo_m6_i_updates(address, hi) != 0
        }
    }
}

fn partial_uniform(lo: u64, len: u64, check: bool) -> bool {
    let Some(hi) = lo.checked_add(len) else {
        return true;
    };
    unsafe {
        if feo_m6_i_alias(lo, hi) != 0 {
            return true;
        }
        if feo_m6_i_hits(lo, hi) == 0 || feo_m6_i_covers(lo, hi) != 0 {
            return false;
        }
        let mut cpu = ptr::null();
        if feo_m6_i_shadow(lo, hi, &mut cpu) == 0 {
            let refused = state().refused;
            *refused = (*refused).wrapping_add(1);
            return true;
        }
        check && check_shadow(lo, len as usize, cpu)
    }
}

struct RegistryLock;
impl RegistryLock {
    fn enter() -> Self {
        unsafe { feo_m6_i_lock(1) };
        Self
    }
}
impl Drop for RegistryLock {
    fn drop(&mut self) {
        unsafe { feo_m6_i_lock(0) }
    }
}

impl Reflection {
    fn bindings(&self) -> &[Binding] {
        if self.count <= 0 {
            return &[];
        }
        unsafe { slice::from_raw_parts(self.bindings, self.count as usize) }
    }

    fn extent(&self, reg: usize, size: u64) -> u64 {
        if !self.extent.is_null() {
            let end = u64::from(unsafe { *self.extent.add(reg) });
            if end != 0 {
                return size.min(end);
            }
        }
        size
    }

    fn mirror(&self, st: usize) -> bool {
        if self.stage >= 6 {
            return false;
        }
        self.bindings().iter().any(|b| {
            let reg = usize::from(b.reg);
            match b.kind {
                GMEM | IMGU | IMGQ | IMGP | TBUFU => true,
                IMG if b.write != 0 => true,
                IMG if reg >= 32 => false,
                IMG | TBUF => {
                    let mut t = MaybeUninit::uninit();
                    unsafe {
                        feo_m6_i_fetch(st as i32, self.stage, b, t.as_mut_ptr()) > 0
                            && feo_m6_i_overlap(t.as_ptr(), (b.kind == IMG).into()) != 0
                    }
                }
                SBUFQ => pointer_hit(unsafe { feo_m6_i_address(st as i32, b) }, true),
                SBUFU if b.n != 0 || reg >= SLOTS => true,
                SBUFU | SBUFP | CBUF | UBOP | TEXU | SAMPU if reg < SLOTS => {
                    let Range { address, size } = state().buffer(st, reg, b.kind == SBUFP);
                    if b.kind == SBUFP && size == 0 {
                        return pointer_hit(address, true);
                    }
                    let len = if b.kind == CBUF {
                        self.extent(reg, size)
                    } else {
                        size.max(1)
                    };
                    address != 0
                        && (mirror_hit(address, len)
                            || (b.kind == SBUFU
                                && pointer_hit(unsafe { feo_m6_i_address(st as i32, b) }, true)))
                }
                _ => false,
            }
        })
    }

    fn update_binding(&self, st: usize, b: &Binding) -> bool {
        let reg = usize::from(b.reg);
        match b.kind {
            GMEM => return unsafe { feo_m6_i_hits(0, u64::MAX) != 0 },
            SBUFQ => return pointer_hit(unsafe { feo_m6_i_address(st as i32, b) }, false),
            _ if reg >= SLOTS => return false,
            _ => {}
        }
        let Range { address, size } = state().buffer(st, reg, b.kind == SBUFP);
        if address == 0 {
            return false;
        }
        match b.kind {
            CBUF => partial_uniform(address, self.extent(reg, size), true),
            TEXU | SAMPU | SBUFU | IMGU | TBUFU => {
                // Arrays are packed at 8-byte intervals from the beginning
                // of the slot. A separate sampler word can live in another.
                let (start, span) = if b.n != 0 {
                    (address, 8 * u64::from(b.n))
                } else {
                    (
                        address.wrapping_add(u64::from(b.offset)),
                        if b.kind == SBUFU { 8 } else { 4 },
                    )
                };
                if partial_uniform(start, span, false) {
                    return true;
                }
                let other = usize::from(b.sampler_reg);
                if b.sampler_offset != 0 && other < SLOTS {
                    let addr = state().buffer(st, other, false).address;
                    if partial_uniform(addr.wrapping_add(u64::from(b.sampler_offset - 1)), 4, false)
                    {
                        return true;
                    }
                }
                if b.kind != SBUFU {
                    return false;
                }
                if b.n != 0 {
                    unsafe { feo_m6_i_hits(0, u64::MAX) != 0 }
                } else {
                    pointer_hit(unsafe { feo_m6_i_address(st as i32, b) }, false)
                }
            }
            SBUFP if size == 0 => pointer_hit(address, false),
            SBUFP | UBOP => size != 0 && update_hit(address, size),
            _ => false,
        }
    }

    // Return whether a bound buffer texture overlaps updates, and whether the
    // absence of buffer textures can be cached until the next registration.
    fn texture_scan(&self, st: usize, indices: &[u8]) -> (bool, bool) {
        if indices.is_empty() {
            return (false, true);
        }
        let _lock = RegistryLock::enter();
        let mut keep = true;
        for &i in indices {
            let b = &self.bindings()[usize::from(i)];
            let count = match b.kind {
                TEXP | TEXH | IMGP => {
                    if b.texture_type == 9 || (b.kind == TEXP && b.fetch_1d != 0) {
                        return (true, false);
                    }
                    continue;
                }
                IMG if b.reg < 32 => 1,
                TEX | TBUF => 1,
                TEXD => b.n.min(128),
                TEXU | TBUFU | IMGU | IMGQ | TEXA => {
                    keep = false;
                    match b.kind {
                        TEXA => b.n,
                        IMGU | IMGQ => 1,
                        _ => b.n.max(1),
                    }
                }
                _ => continue,
            };
            for k in 0..count {
                let mut span = Range::default();
                if unsafe { feo_m6_i_buffer(st as i32, b, k.into(), &mut span) } != 0 {
                    keep = false;
                    if update_hit(span.address, span.size) {
                        return (true, false);
                    }
                }
            }
        }
        (false, keep)
    }

    fn list(&self, shader: Obj, textures: bool) -> &[u8] {
        let mut list = ptr::null();
        let count = unsafe { feo_m6_i_list(shader, textures.into(), &mut list) };
        if count <= 0 {
            return &[];
        }
        unsafe { slice::from_raw_parts(list, count as usize) }
    }

    fn full_scan(&self, shader: Obj, st: usize) -> bool {
        let s = state();
        unsafe {
            if *s.pending != 0 {
                let generation = s.registration();
                if *self.textures != *s.args.add(st) || *self.registration != generation {
                    let (hit, keep) = self.texture_scan(st, self.list(shader, true));
                    if keep {
                        *self.textures = *s.args.add(st);
                        *self.registration = generation;
                    } else {
                        *self.textures = 0;
                    }
                    if hit {
                        return true;
                    }
                }
            }
        }
        self.list(shader, false)
            .iter()
            .any(|&i| self.update_binding(st, &self.bindings()[usize::from(i)]))
    }

    fn changed_uniforms(&self, shader: Obj, st: usize, kept: u64) -> bool {
        unsafe {
            if *self.n == 0 {
                let mut n = 0;
                for (index, b) in self.bindings().iter().enumerate() {
                    if usize::from(b.reg) < SLOTS
                        && matches!(b.kind, CBUF | UBOP | TEXU | SAMPU | SBUFU | IMGU | TBUFU)
                    {
                        if n == UNIFORM_LIMIT {
                            *self.n = u8::MAX;
                            return self.full_scan(shader, st);
                        }
                        *self.indices.add(n) = index as u8;
                        n += 1;
                    }
                }
                *self.n = n as u8 + 1;
            }
            let slot = state().slot.add(st);
            for i in 0..usize::from(*self.n - 1) {
                let b = &self.bindings()[usize::from(*self.indices.add(i))];
                let (reg, other) = (usize::from(b.reg), usize::from(b.sampler_reg));
                if reg < SLOTS
                    && (*slot)[reg] <= kept
                    && (b.sampler_offset == 0 || other >= SLOTS || (*slot)[other] <= kept)
                {
                    continue;
                }
                if self.update_binding(st, b) {
                    return true;
                }
            }
        }
        false
    }

    fn current(&self, st: usize, sparse: u64, registration: u64) -> bool {
        let s = state();
        unsafe {
            *self.version == *s.version
                && *self.sparse == sparse
                && *self.args == *s.args.add(st)
                && *self.feedback == registration
        }
    }

    fn uniform_generation(&self, st: usize, envelope_valid: bool) -> u64 {
        let s = state();
        unsafe {
            if *self.envelope != 0 && envelope_valid {
                *s.deferred.add(st)
            } else {
                *s.uniform.add(st)
            }
        }
    }

    fn updates(&self, shader: Obj, st: usize) -> bool {
        let s = state();
        let registration = s.registration();
        let sparse = s.generation();
        let valid = s.envelope_valid(sparse);
        unsafe {
            if self.current(st, sparse, registration) {
                let generation = self.uniform_generation(st, valid);
                if *self.uniform == generation {
                    return false;
                }
                if *self.n != u8::MAX {
                    let hits = *s.hits;
                    let result = self.changed_uniforms(shader, st, *self.uniform);
                    if !result && *s.hits == hits {
                        *self.uniform = generation;
                    } else {
                        *self.version = 0;
                    }
                    return result;
                }
            }
            let hits = *s.hits;
            let result = self.full_scan(shader, st);
            if !result
                && *s.hits == hits
                && *self.textures == *s.args.add(st)
                && *self.registration == registration
            {
                // A binding carrying a handle may point inside the envelope
                // even when the uniform containing that handle is outside it.
                *self.envelope = (valid && feo_m6_i_cbuf(shader) != 0).into();
                *self.args = *s.args.add(st);
                *self.version = *s.version;
                *self.sparse = sparse;
                *self.feedback = registration;
                *self.uniform = self.uniform_generation(st, valid);
            } else {
                *self.version = 0;
            }
            result
        }
    }
}

fn shader_hit(shader: Obj, st: usize, mirror: bool) -> bool {
    if shader.is_null() {
        return false;
    }
    let info = unsafe { feo_m6_i_reflect(shader) };
    if mirror {
        info.mirror(st)
    } else {
        info.updates(shader, st)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn ubd_conflict_sh(shader: Obj, stage: i32) -> i32 {
    // Geometry and mesh helpers also call this entry point directly.
    (stage as usize >= STAGES || shader_hit(shader, stage as usize, false)).into()
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m6_i_dispatch(shader: Obj, indirect: u64, mirror: i32) -> i32 {
    let mirror = mirror != 0;
    let hit = indirect != 0
        && if mirror {
            mirror_hit(indirect, 12)
        } else {
            update_hit(indirect, 12)
        };
    (hit || shader_hit(shader, 5, mirror)).into()
}

struct Inputs<'a> {
    draw: Option<&'a Draw>,
    indexed: Option<&'a Indexed>,
}

impl Inputs<'_> {
    fn commands(&self) -> (u64, u64) {
        match (self.draw, self.indexed) {
            (Some(d), _) => (d.indirect, d.count_buffer),
            (_, Some(i)) => (i.indirect, i.count_buffer),
            _ => (0, 0),
        }
    }

    fn outside_updates(&self, valid: bool) -> bool {
        if let Some(i) = self.indexed
            && i.ibuf != 0
        {
            let len = i.byte_count();
            if !valid || i.indirect != 0 || (len != 0 && !state().outside(i.ibuf, len)) {
                return false;
            }
        }
        let (indirect, _) = self.commands();
        indirect == 0 || (valid && state().outside(indirect, 32))
    }

    fn command_hit(&self, mirror: bool) -> bool {
        if let Some(i) = self.indexed
            && i.ibuf != 0
        {
            let hit = if i.indirect != 0 {
                pointer_hit(i.ibuf, mirror)
            } else if mirror {
                let len = (i.count as u64).wrapping_mul(4);
                i.ibuf.checked_add(len).is_none() || mirror_hit(i.ibuf, len)
            } else {
                let len = i.byte_count();
                len != 0 && update_hit(i.ibuf, len)
            };
            if hit {
                return true;
            }
        }
        let (indirect, count) = self.commands();
        if mirror {
            pointer_hit(indirect, true) || (count != 0 && mirror_hit(count, 4))
        } else {
            indirect != 0 && update_hit(indirect, 32)
        }
    }

    fn conflicts(&self, program: Obj, mirror: bool) -> bool {
        if mirror && program.is_null() {
            return true;
        }
        let s = state();
        unsafe {
            let vs = if program.is_null() {
                ptr::null_mut()
            } else {
                feo_m6_i_shader(program, 0)
            };
            let mut mask = if vs.is_null() {
                u16::MAX
            } else {
                feo_m6_i_streams(vs) as u16
            };
            if !mirror {
                let sparse = s.generation();
                if *s.v_version != *s.version || *s.v_sparse != sparse {
                    *s.clean = 0;
                    *s.v_version = *s.version;
                    *s.v_sparse = sparse;
                } else if !program.is_null() && mask & !*s.clean == 0 {
                    let valid = s.envelope_valid(sparse);
                    if self.outside_updates(valid) {
                        let generation = s.registration();
                        if [vs, feo_m6_i_shader(program, 1)]
                            .into_iter()
                            .enumerate()
                            .all(|(st, sh)| {
                                if sh.is_null() {
                                    return true;
                                }
                                let info = feo_m6_i_reflect(sh);
                                info.current(st, sparse, generation)
                                    && *info.uniform == info.uniform_generation(st, valid)
                            })
                        {
                            return false;
                        }
                    }
                }
                mask &= !*s.clean;
            }
            while mask != 0 {
                let i = mask.trailing_zeros();
                mask &= mask - 1;
                let Range { address, size } = *s.vertex.add(i as usize);
                if address != 0
                    && size != 0
                    && (address.checked_add(size).is_none()
                        || if mirror {
                            mirror_hit(address, size)
                        } else {
                            update_hit(address, size)
                        })
                {
                    return true;
                }
                if !mirror {
                    *s.clean |= 1 << i;
                }
            }
            if self.command_hit(mirror) {
                return true;
            }
            !program.is_null()
                && (0..if mirror { 5 } else { 2 }).any(|st| {
                    shader_hit(
                        if st == 0 {
                            vs
                        } else {
                            feo_m6_i_shader(program, st)
                        },
                        st as usize,
                        mirror,
                    )
                })
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m6_i_draw(
    program: Obj,
    draw: *const Draw,
    indexed: *const Indexed,
    mirror: i32,
) -> i32 {
    let inputs = unsafe {
        Inputs {
            draw: draw.as_ref(),
            indexed: indexed.as_ref(),
        }
    };
    inputs.conflicts(program, mirror != 0).into()
}

// Face-split passes can share a tile when their mip extents and formats
// agree. A read depends on both the texture serial and the storage range.
// Separate levels of a single texture may be written together, provided
// their layer sets are disjoint when the levels match.
const FACES: usize = 8;
const JOIN_LIMIT: usize = FACES - 1;
const TAKEN_LIMIT: usize = 64;
const VISIBILITY_SLOTS: usize = 8192;
const READ_LIMIT: usize = 128;
const WRITE_LIMIT: usize = 48;

#[repr(C)]
#[derive(Clone, Copy)]
struct View {
    flags: u8,
    target: u8,
    level: u8,
    levels: u8,
    format: u16,
    layer: u16,
    rest: Opaque<8>,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Targets {
    count: i32,
    color: [*const Texture; FACES],
    views: [View; FACES],
    active: [u8; FACES],
    depth: *const Texture,
    remaining: Opaque<24>,
}

impl Targets {
    fn level(&self, index: usize) -> usize {
        if self.active[index] != 0 && self.views[index].flags & 1 != 0 {
            self.views[index].level.into()
        } else {
            0
        }
    }

    fn active_count(&self) -> usize {
        self.count.clamp(0, FACES as i32) as usize
    }

    fn consecutive(&self) -> usize {
        self.color[..self.active_count()]
            .iter()
            .take_while(|t| !t.is_null())
            .count()
    }

    fn shape(&self, count: usize) -> Option<Shape> {
        if !(1..=FACES).contains(&count) || self.color[0].is_null() {
            return None;
        }
        let size = unsafe { feo_m6_f_size(self.color[0]) };
        let serial = unsafe { (*self.color[0]).serial };
        let mut views = [(0, 0); FACES];
        for (i, entry) in views.iter_mut().enumerate().take(count) {
            let texture = unsafe { self.color[i].as_ref()? };
            if texture.serial != serial || self.active[i] == 0 || self.views[i].flags & 6 != 2 {
                return None;
            }
            *entry = (self.level(i), usize::from(self.views[i].layer));
        }
        size.layers(&views[..count])
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct FacePlan {
    on: i32,
    count: i32,
    format: u32,
}

#[repr(C)]
struct FaceDraw {
    op: *const u8,
    targets: Targets,
    level: usize,
    slice: usize,
    serial: u64,
    count: i32,
    layer: [u8; FACES],
    pipelines: [Obj; FACES],
}

#[repr(C)]
struct Faces {
    targets: *mut Targets,
    has_rt: *mut i32,
    has_sc: *const i32,
    scissor: *const [i32; 4],
    feedback: *const i32,
    discard: *const i32,
    plan: *const FacePlan,
    pipelines: *mut Obj,
    draws: *mut FaceDraw,
    planned: *mut i32,
    drain: *mut i32,
    mirrors: *const i32,
    taken: *mut *const u8,
    count: *mut i32,
    serial: *mut u64,
    moved: *mut u64,
    faces: *mut i32,
    physical: *mut i32,
    layers: *mut u8,
}

#[repr(C)]
struct FaceSize {
    width: usize,
    height: usize,
    levels: usize,
    layers: usize,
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
#[repr(C)]
struct Cursor {
    next: *const u8,
    returns: [*const u8; 8],
    depth: i32,
    handle: i32,
    bad: i32,
    pass_multi: i32,
}

const _: () = {
    assert!(size_of::<Targets>() == 240 && offset_of!(Targets, depth) == 208);
    assert!(size_of::<View>() == 16 && offset_of!(View, layer) == 6);
    assert!(size_of::<FaceDraw>() == 352 && offset_of!(FaceDraw, pipelines) == 288);
    assert!(size_of::<Faces>() == 152 && size_of::<FacePlan>() == 12);
    assert!(size_of::<Command>() == 16 && size_of::<Cursor>() == 88);
};

unsafe extern "C" {
    static feo_m6_f_state: Faces;
    fn nvn_sparse_alias(lo: u64, hi: u64) -> i32;
    fn feo_op_next(cursor: *mut Cursor, handles: *const u64, count: i32) -> Command;
}

unsafe extern "C-unwind" {
    fn feo_m6_f_size(texture: *const Texture) -> FaceSize;
    fn feo_m6_f_cull() -> i32;
    fn feo_m6_f_op(op: u32, payload: *const u8) -> i32;
    fn feo_m6_f_program() -> Obj;
    fn feo_m6_f_test(pr: Obj, draw: *const Draw, indexed: *const Indexed);
    fn feo_m6_f_prepare(pr: Obj, draw: *const Draw, indexed: *const Indexed);
    fn feo_m6_f_moved(index: i32);
    fn feo_m6_f_replay(scan: Obj, encoder: Obj, count: i32);
    fn feo_m6_f_encode(encoder: Obj, pr: Obj, draw: *const Draw, indexed: *const Indexed) -> i32;
}

fn faces() -> &'static Faces {
    unsafe { &feo_m6_f_state }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Access {
    serial: u64,
    lo: u64,
    hi: u64,
}

impl Access {
    fn resource(serial: u64, range: Range) -> Option<Self> {
        let Range { address: lo, size } = range;
        let hi = if lo == 0 {
            0
        } else {
            let end = lo.checked_add(size)?;
            if end == lo || unsafe { nvn_sparse_alias(lo, end) } != 0 {
                return None;
            }
            end
        };
        Some(Self { serial, lo, hi })
    }

    fn texture(tex: &Texture) -> Option<Self> {
        Self::resource(
            tex.serial,
            Range {
                address: tex.address,
                size: tex.size,
            },
        )
    }

    fn overlaps(self, other: Self) -> bool {
        (self.serial != 0 && self.serial == other.serial)
            || (self.hi != 0 && other.hi != 0 && self.lo < other.hi && other.lo < self.hi)
    }
}

struct Reads {
    values: [MaybeUninit<Access>; READ_LIMIT],
    count: usize,
}

impl Reads {
    fn new() -> Self {
        Self {
            values: [MaybeUninit::uninit(); READ_LIMIT],
            count: 0,
        }
    }

    fn items(&self) -> &[Access] {
        // Only the populated prefix is read. Avoid clearing three KiB for
        // every speculative draw on the render thread.
        unsafe { slice::from_raw_parts(self.values.as_ptr().cast(), self.count) }
    }

    fn add(&mut self, value: Access) -> Option<()> {
        if (value.serial == 0 && value.hi == 0) || self.items().contains(&value) {
            return Some(());
        }
        self.values.get_mut(self.count)?.write(value);
        self.count += 1;
        Some(())
    }

    fn collect(program: Obj, input: &Inputs<'_>) -> Option<Self> {
        let f = faces();
        if unsafe { *f.feedback != 0 || *f.discard != 0 } || input.commands() != (0, 0) {
            return None;
        }
        let mut reads = Self::new();
        for i in 0..SLOTS {
            reads.add(Access::resource(0, unsafe { *state().vertex.add(i) })?)?;
        }
        if let Some(i) = input.indexed {
            if !(0..=2).contains(&i.kind) || i.count <= 0 {
                return None;
            }
            reads.add(Access::resource(
                0,
                Range {
                    address: i.ibuf,
                    size: i.byte_count(),
                },
            )?)?;
        }
        for st in 0..2 {
            let sh = unsafe { feo_m6_i_shader(program, st) };
            if sh.is_null() {
                continue;
            }
            let info = unsafe { feo_m6_i_reflect(sh) };
            if info.dynamic != 0 {
                return None;
            }
            for b in info.bindings() {
                let reg = usize::from(b.reg);
                match b.kind {
                    CBUF | UBOP if reg < SLOTS => {
                        reads.add(Access::resource(
                            0,
                            state().buffer(st as usize, reg, false),
                        )?)?;
                    }
                    // Samplers and driver-provided blocks have no additional
                    // guest memory input. Unknown kinds prohibit speculation.
                    2 | 7..=11 | SAMPU | 15 | 18 | 20 | 23 | 25..=27 | 32 | 34 | 35 => {}
                    TEX | IMG => {
                        if (b.kind == TEX && reg >= 256)
                            || (b.kind == IMG && (reg >= 32 || b.write != 0 || b.atomic != 0))
                        {
                            return None;
                        }
                        let mut texture = MaybeUninit::uninit();
                        match unsafe { feo_m6_i_fetch(st, st, b, texture.as_mut_ptr()) } {
                            0 => continue,
                            1 => {
                                reads.add(Access::texture(unsafe { texture.assume_init_ref() })?)?
                            }
                            _ => return None,
                        }
                    }
                    _ => return None,
                }
            }
        }
        Some(reads)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Region {
    level: usize,
    lo: usize,
    hi: usize,
}

impl Region {
    fn overlaps(self, other: Self) -> bool {
        self.level == other.level && self.hi >= other.lo && other.hi >= self.lo
    }
}

#[derive(Clone, Copy)]
struct Shape {
    region: Region,
    extent: [usize; 3],
    layers: [u8; FACES],
}

impl FaceSize {
    fn layers(&self, views: &[(usize, usize)]) -> Option<Shape> {
        let &(level, _) = views.first()?;
        if level >= self.levels || views.len() > FACES {
            return None;
        }
        let mut lo = usize::MAX;
        let mut hi = 0;
        for &(l, layer) in views {
            if l != level || layer >= self.layers {
                return None;
            }
            lo = lo.min(layer);
            hi = hi.max(layer);
        }
        // A single render-pass array must cover exactly the visited layers.
        if hi - lo + 1 != views.len() {
            return None;
        }
        let mut layers = [0; FACES];
        let mut mask = 0u8;
        for (offset, &(_, layer)) in layers.iter_mut().zip(views) {
            *offset = (layer - lo) as u8;
            mask |= 1 << *offset;
        }
        if mask.count_ones() as usize != views.len() {
            return None;
        }
        let mip = |size: usize| size.checked_shr(level as u32).unwrap_or(0).max(1);
        Some(Shape {
            region: Region { level, lo, hi },
            extent: [mip(self.width), mip(self.height), views.len()],
            layers,
        })
    }
}

#[derive(Clone, Copy, Default)]
struct Write {
    target: Access,
    region: Region,
}

struct Planner {
    faces: usize,
    format: u32,
    extent: [usize; 3],
    limit: usize,
    passed: usize,
    writes: [Write; WRITE_LIMIT],
    count: usize,
    reads: Reads,
}

fn join_limit(bpp: usize, visibility: bool, used: usize) -> usize {
    // Apple GPU families 7 and 8 provide a 64-byte color tile budget.
    // Each joined visible draw needs its own counter within the encoder.
    let mut count = 64usize
        .checked_div(bpp)
        .unwrap_or(0)
        .saturating_sub(1)
        .min(JOIN_LIMIT);
    if visibility && used < VISIBILITY_SLOTS {
        count = count.min(VISIBILITY_SLOTS - used - 1);
    }
    count
}

fn clip([x, y, w, h]: [i32; 4], width: usize, height: usize) -> Option<[usize; 4]> {
    let x0 = i64::from(x.max(0));
    let y0 = i64::from(y.max(0));
    let x1 = (i64::from(x) + i64::from(w)).min(width as i64);
    let y1 = (i64::from(y) + i64::from(h)).min(height as i64);
    (x1 > x0 && y1 > y0).then_some([
        x0 as usize,
        y0 as usize,
        (x1 - x0) as usize,
        (y1 - y0) as usize,
    ])
}

impl Planner {
    fn new(
        program: Obj,
        input: &Inputs<'_>,
        bpp: usize,
        visibility: bool,
        used: usize,
    ) -> Option<Self> {
        let f = faces();
        let limit = join_limit(bpp, visibility, used);
        if limit == 0 {
            return None;
        }
        let plan = unsafe { *f.plan };
        let targets = unsafe { *f.targets };
        let faces = plan.count as usize;
        let shape = targets.shape(faces)?;
        let reads = Reads::collect(program, input)?;
        let mut writes = [Write::default(); WRITE_LIMIT];
        writes[0] = Write {
            target: Access::texture(unsafe { &*targets.color[0] })?,
            region: shape.region,
        };
        Some(Self {
            faces,
            format: plan.format,
            extent: shape.extent,
            limit,
            passed: 0,
            writes,
            count: 1,
            reads,
        })
    }

    fn independent(&self, reads: &Reads, write: Write) -> bool {
        let previous = &self.writes[..self.count];
        if reads
            .items()
            .iter()
            .any(|r| previous.iter().any(|w| r.overlaps(w.target)))
        {
            return false;
        }
        if previous.iter().any(|w| {
            if w.target.serial == write.target.serial {
                w.region.overlaps(write.region)
            } else {
                w.target.overlaps(write.target)
            }
        }) {
            return false;
        }
        !self
            .reads
            .items()
            .iter()
            .chain(reads.items())
            .any(|r| r.overlaps(write.target))
    }

    fn candidate(&self, target: &Targets, reads: &Reads, access: Access) -> Option<Shape> {
        if target.consecutive() != self.faces {
            return None;
        }
        let shape = target.shape(self.faces)?;
        let f = faces();
        unsafe {
            if shape.extent != self.extent
                || feo_m6_f_cull() == 3
                || (*f.has_sc != 0
                    && *f.discard == 0
                    && clip(*f.scissor, self.extent[0], self.extent[1]).is_none())
            {
                return None;
            }
        }
        self.independent(
            reads,
            Write {
                target: access,
                region: shape.region,
            },
        )
        .then_some(shape)
    }

    fn visit(&mut self, command: *const u8, program: Obj, input: &Inputs<'_>) -> Option<()> {
        let f = faces();
        unsafe {
            if program.is_null()
                || feo_m6_i_shader(program, 0).is_null()
                || feo_m6_i_shader(program, 1).is_null()
                || (2..5).any(|i| !feo_m6_i_shader(program, i).is_null())
                || *f.has_rt == 0
            {
                return None;
            }
        }
        let target = unsafe { *f.targets };
        if !target.depth.is_null() || target.consecutive() == 0 {
            return None;
        }
        let reads = Reads::collect(program, input)?;
        let mut outputs = [Access::default(); FACES];
        for (i, output) in outputs.iter_mut().enumerate().take(target.active_count()) {
            if let Some(t) = unsafe { target.color[i].as_ref() } {
                *output = Access::texture(t)?;
            }
        }
        let (d, x) = input.pointers();
        let join = self
            .candidate(&target, &reads, outputs[0])
            .filter(|_| unsafe {
                feo_m6_f_test(program, d, x);
                let p = *f.plan;
                p.on != 0 && p.count as usize == self.faces && p.format == self.format
            });
        for &item in reads.items() {
            self.reads.add(item)?;
        }
        if self.count == WRITE_LIMIT {
            return None;
        }
        if let Some(shape) = join {
            unsafe {
                let draw = f.draws.add(*f.planned as usize);
                *f.planned += 1;
                draw.write(FaceDraw {
                    op: command,
                    targets: *f.targets,
                    level: shape.region.level,
                    slice: shape.region.lo,
                    serial: outputs[0].serial,
                    count: self.faces as i32,
                    layer: shape.layers,
                    pipelines: f.pipelines.cast::<[Obj; FACES]>().read(),
                });
                feo_m6_f_prepare(program, d, x);
                if *f.mirrors != 0
                    && *f.drain == 0
                    && (feo_m6_i_overlap(target.color[0], 1) != 0 || input.conflicts(program, true))
                {
                    *f.drain = 1;
                }
            }
            self.writes[self.count] = Write {
                target: outputs[0],
                region: shape.region,
            };
            self.count += 1;
        } else {
            self.passed += 1;
            // Every attachment, including those after holes, may be written.
            for (i, &output) in outputs.iter().enumerate().take(target.active_count()) {
                if target.color[i].is_null() {
                    continue;
                }
                let level = target.level(i);
                if self.writes[..self.count].iter().any(|w| {
                    w.target.serial == output.serial
                        && w.region.level == level
                        && w.region.hi == usize::MAX
                }) {
                    continue;
                }
                *self.writes.get_mut(self.count)? = Write {
                    target: output,
                    region: Region {
                        level,
                        lo: 0,
                        hi: usize::MAX,
                    },
                };
                self.count += 1;
            }
        }
        Some(())
    }
}

impl Inputs<'_> {
    fn pointers(&self) -> (*const Draw, *const Indexed) {
        (
            self.draw.map_or(ptr::null(), ptr::from_ref),
            self.indexed.map_or(ptr::null(), ptr::from_ref),
        )
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m6_f_plan(
    program: Obj,
    draw: *const Draw,
    indexed: *const Indexed,
    serial: u64,
    bpp: usize,
    visibility: i32,
    used: u32,
) {
    let f = faces();
    unsafe {
        if *f.serial != serial {
            *f.count = 0;
            *f.serial = serial;
        }
        if *f.count as usize > TAKEN_LIMIT - JOIN_LIMIT {
            return;
        }
        let input = Inputs {
            draw: draw.as_ref(),
            indexed: indexed.as_ref(),
        };
        if let Some(mut planner) =
            Planner::new(program, &input, bpp, visibility != 0, used as usize)
        {
            feo_m6_f_replay(ptr::from_mut(&mut planner).cast(), ptr::null_mut(), 0);
        }
    }
}

fn taken(command: *const u8, consume: bool) -> bool {
    let f = faces();
    unsafe {
        let n = *f.count as usize;
        if let Some(i) = slice::from_raw_parts(f.taken, n)
            .iter()
            .position(|&p| p == command)
        {
            if consume {
                *f.count -= 1;
                *f.taken.add(i) = *f.taken.add(n - 1);
            }
            return true;
        }
    }
    false
}

#[unsafe(no_mangle)]
unsafe extern "C" fn fsm_take(command: *const u8) -> i32 {
    taken(command, true).into()
}

fn execute_face(k: usize, program: Obj, input: &Inputs<'_>, encoder: Obj) -> bool {
    let f = faces();
    let (d, x) = input.pointers();
    unsafe {
        let draw = f.draws.add(k);
        *f.faces = (*draw).count;
        ptr::copy_nonoverlapping((*draw).layer.as_ptr(), f.layers, FACES);
        ptr::copy_nonoverlapping((*draw).pipelines.as_ptr(), f.pipelines, FACES);
        *f.physical = k as i32 + 1;
        let status = if program.is_null()
            || feo_m6_i_shader(program, 0).is_null()
            || feo_m6_i_shader(program, 1).is_null()
        {
            0
        } else {
            feo_m6_f_encode(encoder, program, d, x)
        };
        *f.physical = 0;
        if status > 0 {
            *f.taken.add(*f.count as usize) = (*draw).op;
            *f.count += 1;
            *f.moved = (*f.moved).wrapping_add(1);
            feo_m6_f_moved(k as i32);
        }
        // A binding upgrade ended the encoder. Remaining draws run in place.
        status >= 0
    }
}

impl Command {
    // Plain inline draws omit their indirect fields. Zero those fields, as
    // draw_rec and draw_idx_rec do, and avoid aliasing the live command bytes.
    unsafe fn expand<T>(&self) -> T {
        let mut result = MaybeUninit::<T>::zeroed();
        let size = (self.header.size as usize).saturating_sub(size_of::<Header>());
        unsafe {
            ptr::copy_nonoverlapping(
                self.address.add(8),
                result.as_mut_ptr().cast(),
                size.min(size_of::<T>()),
            );
            result.assume_init()
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m6_f_walk(
    scan: Obj,
    encoder: Obj,
    count: i32,
    cursor: *mut Cursor,
    handles: *const u64,
    remaining: i32,
) {
    let f = faces();
    let mut planner = unsafe { scan.cast::<Planner>().as_mut() };
    let mut k = 0;
    for _ in 0..if planner.is_some() { 2048 } else { 4096 } {
        if let Some(p) = planner.as_ref() {
            if p.passed >= 32 || unsafe { *f.planned } as usize >= p.limit {
                break;
            }
        } else if k >= count as usize {
            break;
        }
        let command = unsafe { feo_op_next(cursor, handles, remaining) };
        if command.address.is_null() {
            break;
        }
        let op = command.header.op;
        let payload = unsafe { command.address.add(8) };
        match op {
            8 => unsafe {
                f.targets.write(payload.cast::<Targets>().read_unaligned());
                *f.has_rt = 1;
            },
            28 => continue,
            25 | 26 => {
                if planner.is_some() {
                    if taken(command.address, false) {
                        continue;
                    }
                } else if command.address != unsafe { (*f.draws.add(k)).op } {
                    continue;
                }
                let draw = (op == 25).then(|| unsafe { command.expand::<Draw>() });
                let indexed = (op == 26).then(|| unsafe { command.expand::<Indexed>() });
                let input = Inputs {
                    draw: draw.as_ref(),
                    indexed: indexed.as_ref(),
                };
                let program = unsafe { feo_m6_f_program() };
                if let Some(p) = planner.as_mut() {
                    if p.visit(command.address, program, &input).is_none() {
                        break;
                    }
                } else {
                    if !execute_face(k, program, &input, encoder) {
                        break;
                    }
                    k += 1;
                }
            }
            7 if planner.is_some() => break,
            _ => {
                if unsafe { feo_m6_f_op(op, payload) } == 0 {
                    break;
                }
            }
        }
    }
}

// Both indirect conversion and widening look ahead to the next buffer write.
// The replay cursor and job builders already live in the command and index
// modules. Use their C ABI so the same cache and selector serve both passes.
#[repr(C)]
#[derive(Clone, Copy)]
struct Restart {
    on: u32,
    index: u32,
}

#[repr(C)]
struct Position {
    next: *const *const u8,
    returns: *const *const u8,
    depth: *const i32,
    rest: *const *const u64,
    remaining: *const i32,
    epoch: *const u64,
    submission: *const u64,
    restart: *const Restart,
    pending: *const i32,
    full: u32,
}

#[repr(C)]
struct Version {
    epoch: u64,
    submission: u64,
    pool: u64,
    sparse: u64,
}

#[repr(C, align(8))]
struct RestartEntry(Opaque<72>);

#[repr(C)]
struct RestartCache {
    entries: [RestartEntry; 256],
    count: i32,
    unknown: i32,
    lo: u64,
    hi: u64,
    writer: u64,
    version: Version,
}

const _: () = {
    assert!(size_of::<Position>() == 80 && offset_of!(Position, restart) == 56);
    assert!(size_of::<RestartCache>() == 18496 && offset_of!(RestartCache, version) == 18464);
};

unsafe extern "C" {
    static feo_m6_ix_position: Position;
    fn feo_op_select(
        cursor: *mut Cursor,
        handles: *const u64,
        count: i32,
        budget: *mut i32,
        mode: u32,
    ) -> Command;
    fn feo_ix_lookup(
        entries: Obj,
        count: *mut i32,
        d: *const Draw,
        x: *const Indexed,
        insert: i32,
    ) -> *const c_void;
    fn feo_ix_wide_lookup(
        entries: Obj,
        count: *mut i32,
        x: *const Indexed,
        insert: i32,
    ) -> *const c_void;
}
unsafe extern "C-unwind" {
    fn ixc_wanted(d: *const core::ffi::c_void, x: *const core::ffi::c_void) -> i32;
    fn feo_ix_wide_wanted(x: *const core::ffi::c_void, restart: Restart) -> i32;
    fn feo_ix_version() -> Version;
    fn feo_ix_find(
        cache: *const RestartCache,
        x: *const Indexed,
        marker: u64,
    ) -> *const RestartEntry;
    fn feo_ix_scan(
        cache: *mut RestartCache,
        x: *const Indexed,
        restart: Restart,
        next: *const u8,
        returns: *const *const u8,
        depth: i32,
        handles: *const u64,
        count: i32,
        full: u32,
    ) -> i32;
    fn feo_ix_restart_jobs(start: *mut RestartEntry, count: i32, gpu: *mut u64) -> i32;
    fn feo_m6_ix_land();
}

impl Position {
    fn cursor(&self) -> Option<Cursor> {
        let next = unsafe { *self.next };
        let depth = unsafe { *self.depth };
        if next.is_null() || !(0..=8).contains(&depth) {
            return None;
        }
        let mut cursor = Cursor {
            next,
            returns: [ptr::null(); 8],
            depth,
            handle: 0,
            bad: 0,
            pass_multi: 0,
        };
        if depth != 0 {
            unsafe {
                ptr::copy_nonoverlapping(self.returns, cursor.returns.as_mut_ptr(), depth as usize)
            };
        }
        Some(cursor)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m6_ix_batch(
    entries: Obj,
    count: *mut i32,
    epoch: *mut u64,
    submission: *mut u64,
    writer: *mut u64,
    draw: *const Draw,
    indexed: *const Indexed,
    mode: u32,
) -> i32 {
    let wide = mode == 2;
    let capacity = if wide { 256 } else { 128 };
    unsafe {
        let p = &feo_m6_ix_position;
        if *epoch != *p.epoch || *submission != *p.submission || *count > capacity - 8 {
            *count = 0;
            *epoch = *p.epoch;
            *submission = *p.submission;
            *writer = u64::MAX;
        }
        let start = *count;
        if wide {
            feo_ix_wide_lookup(entries, count, indexed, 1);
        } else {
            feo_ix_lookup(entries, count, draw, indexed, 1);
        }
        let Some(mut cursor) = p.cursor() else {
            return start;
        };
        let mut budget = 200_000;
        while budget > 0 && *count < capacity {
            let command = feo_op_select(&mut cursor, *p.rest, *p.remaining, &mut budget, mode);
            if command.address.is_null() {
                break;
            }
            if command.header.op == 25 {
                let d = command.expand::<Draw>();
                if ixc_wanted((&raw const d).cast(), ptr::null()) != 0 {
                    feo_ix_lookup(entries, count, &d, ptr::null(), 1);
                }
            } else {
                let i = command.expand::<Indexed>();
                if wide {
                    if feo_ix_wide_wanted((&raw const i).cast(), *p.restart) != 0 {
                        feo_ix_wide_lookup(entries, count, &i, 1);
                    }
                } else if ixc_wanted(ptr::null(), (&raw const i).cast()) != 0 {
                    feo_ix_lookup(entries, count, ptr::null(), &i, 1);
                }
            }
        }
        start
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m6_ix_restart(
    cache: *mut RestartCache,
    draw: *const Indexed,
    gpu: *mut u64,
    first: *mut *const RestartEntry,
) -> i32 {
    unsafe {
        let p = &feo_m6_ix_position;
        *first = ptr::null();
        let start = feo_ix_scan(
            cache,
            draw,
            *p.restart,
            *p.next,
            p.returns,
            *p.depth,
            *p.rest,
            *p.remaining,
            p.full,
        );
        let entries = cache.cast::<RestartEntry>();
        if start < 0 {
            *first = entries.add((-1 - start) as usize);
            return 0;
        }
        let length = (*cache).count - start;
        if length == 0 {
            if !draw.is_null() {
                let rst = *p.restart;
                let marker = if rst.on != 0 {
                    u64::from(rst.index)
                } else {
                    u64::MAX
                };
                *first = feo_ix_find(cache, draw, marker);
            }
            return 0;
        }
        if draw.is_null() && *p.pending != 0 {
            // A prescan lands deferred uploads before executing the reads.
            // Keep the original submission ID so crossing a commit during
            // that landing still invalidates the cache.
            feo_m6_ix_land();
            let now = feo_ix_version();
            (*cache).version.epoch = now.epoch;
            (*cache).version.pool = now.pool;
            (*cache).version.sparse = now.sparse;
        }
        let entry = entries.add(start as usize);
        let count = feo_ix_restart_jobs(entry, length, gpu);
        if count != 0 {
            *first = entry;
        }
        count
    }
}

// Diagnostic only. The copy worker must finish before taking a snapshot and
// the GPU wait may invalidate the original shadow. Match the first ten
// mismatch reports and the driver's running 2,000-check summary.
fn difference(snapshot: &[u8], memory: &[u8]) -> Option<(usize, usize)> {
    let mut offsets = snapshot
        .iter()
        .zip(memory)
        .enumerate()
        .filter_map(|(index, (a, b))| (a != b).then_some(index));
    let first = offsets.next()?;
    Some((first, offsets.count() + 1))
}

fn check_shadow(address: u64, size: usize, source: *const u8) -> bool {
    use std::sync::OnceLock;
    static ENABLED: OnceLock<bool> = OnceLock::new();
    static EQUAL: AtomicU64 = AtomicU64::new(0);
    static DIFFERENT: AtomicU64 = AtomicU64::new(0);
    let enabled=ENABLED.get_or_init(|| unsafe {
        let enabled=!getenv(c"DM_NVN_UBP_CHECK".as_ptr()).is_null();
        if enabled {
            dm_log(c"[dm] [nvn-mtl] DM_NVN_UBP_CHECK: every uniform shadow made from memory is compared with the GPU's memory after the updates land (slow)".as_ptr());
        }
        enabled
    });
    if !enabled {
        return false;
    }
    let s = state();
    // The caller obtained this mapped span from ubp_get. Finish its copy
    // into owned CPU memory before allowing the driver to submit updates.
    unsafe {
        feo_hz_wait(*s.ready);
        let snapshot = slice::from_raw_parts(source, size).to_vec();
        feo_m6_i_wait();
        let memory = slice::from_raw_parts(address as *const u8, size);
        if let Some((first, count)) = difference(&snapshot, memory) {
            if DIFFERENT.fetch_add(1, Ordering::Relaxed) < 10 {
                dm_log(c"[dm] [nvn-mtl] [RED] uniform shadow check: [%#llx +%zu] differs from the GPU's memory in %zu bytes, first at +%zu (shadow %02x, memory %02x) frame %llu pass %llu".as_ptr(),
                    address,size,count,first,i32::from(snapshot[first]),i32::from(memory[first]),
                    (*s.frame).load(Ordering::SeqCst),*s.pass);
            }
        } else {
            EQUAL.fetch_add(1, Ordering::Relaxed);
        }
        let equal = EQUAL.load(Ordering::Relaxed);
        let different = DIFFERENT.load(Ordering::Relaxed);
        if equal.wrapping_add(different).is_multiple_of(2000) {
            dm_log(
                c"[dm] [nvn-mtl] uniform shadow check: %llu equal, %llu different".as_ptr(),
                equal,
                different,
            );
        }
    }
    true
}

#[repr(C)]
struct Arena {
    off: usize,
    cpu: *mut u8,
    gpu: u64,
}

unsafe extern "C-unwind" {
    fn feo_ix_arena(size: usize) -> Arena;
    fn feo_m6_f_source(address: u64, count: usize) -> *const u8;
    fn feo_m6_f_gpu(address: u64, bytes: usize, gpu: *mut u64, len: *mut u64) -> i32;
}

fn widen(bytes: &[u8], output: &mut [MaybeUninit<u16>]) {
    // Independent input and frame-arena slices let LLVM widen whole NEON
    // vectors. The input is byte-aligned and can start at any offset.
    for (dst, &src) in output.iter_mut().zip(bytes) {
        dst.write(u16::from(src));
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m6_f_indices(
    indexed: &Indexed,
    wide: u64,
    gpu: *mut u64,
    length: *mut u64,
) -> i32 {
    let count = indexed.count as usize;
    let size = count.wrapping_mul(if matches!(indexed.kind, 0 | 1) { 2 } else { 4 });
    unsafe {
        if indexed.kind != 0 {
            return feo_m6_f_gpu(indexed.ibuf, size, gpu, length);
        }
        *length = size as u64;
        if wide != 0 {
            *gpu = wide;
            return 1;
        }
        let source = feo_m6_f_source(indexed.ibuf, count);
        if source.is_null() {
            return 0;
        }
        let arena = feo_ix_arena(size.wrapping_add(15) & !15);
        if indexed.count > 0 {
            widen(
                slice::from_raw_parts(source, count),
                slice::from_raw_parts_mut(arena.cpu.cast(), count),
            );
        }
        *gpu = arena.gpu;
        1
    }
}

fn viewport(
    input: Option<([f32; 4], [f32; 2])>,
    lower_left: bool,
    swizzle: u32,
    width: usize,
    height: usize,
) -> Option<[f64; 6]> {
    let mut v = if let Some(([x, y, w, h], [near, far])) = input {
        [x, y, w, h, near, far].map(f64::from)
    } else {
        [0., 0., width as f64, height as f64, 0., 1.]
    };
    // Apply both flips in their original order, retaining signed zero and
    // precision effects even if the swizzle reverses the device flip.
    if lower_left {
        v[1] += v[3];
        v[3] = -v[3];
    }
    match swizzle {
        0 => {}
        0x100 => {
            v[1] += v[3];
            v[3] = -v[3];
        }
        _ => return None,
    }
    Some(v)
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_m6_f_raster(
    vp: *const [f32; 4],
    depth: *const [f32; 2],
    origin: i32,
    swizzle: *const u8,
    width: usize,
    height: usize,
    view: *mut [f64; 6],
    scissor: *mut [usize; 4],
) -> i32 {
    let f = faces();
    unsafe {
        let input = vp.as_ref().map(|v| (*v, *depth));
        let Some(v) = viewport(
            input,
            origin != 0,
            swizzle.cast::<u32>().read_unaligned(),
            width,
            height,
        ) else {
            return 0;
        };
        let rect = if *f.has_sc != 0 && *f.discard == 0 {
            let Some(rect) = clip(*f.scissor, width, height) else {
                return 0;
            };
            rect
        } else {
            [0, 0, width, height]
        };
        if feo_m6_f_cull() == 3 {
            return 0;
        }
        view.write(v);
        scissor.write(rect);
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn face_layers_require_a_contiguous_unique_range() {
        let texture = FaceSize {
            width: 512,
            height: 160,
            levels: 9,
            layers: 64,
        };
        for case in 0..512 {
            let n = 2 + case % 7;
            let start = (case * 13) % (65 - n);
            let level = case % 9;
            let mut views: Vec<_> = (0..n).map(|i| (level, start + (i + case) % n)).collect();
            let shape = texture.layers(&views).unwrap();
            assert_eq!(shape.extent, [512 >> level, (160 >> level).max(1), n]);
            assert_eq!(
                shape.region,
                Region {
                    level,
                    lo: start,
                    hi: start + n - 1
                }
            );
            for (i, layer) in shape.layers.iter().enumerate().take(n) {
                assert_eq!(usize::from(*layer), (i + case) % n);
            }
            views[0] = views[1];
            assert!(texture.layers(&views).is_none());
            views[0] = (level, 64);
            assert!(texture.layers(&views).is_none());
            views[0] = (level + 1, start + case % n);
            assert!(texture.layers(&views).is_none());
        }
    }

    #[test]
    fn texture_reads_consider_serial_and_backing_and_fail_closed_on_capacity() {
        let mut reads = Reads::new();
        for i in 1..=READ_LIMIT as u64 {
            let a = Access {
                serial: i,
                lo: 16 * i,
                hi: 16 * i + 8,
            };
            assert_eq!(reads.add(a), Some(()));
            assert_eq!(reads.add(a), Some(()));
            assert!(a.overlaps(Access {
                serial: 0,
                lo: a.hi - 1,
                hi: a.hi + 2
            }));
            assert!(!a.overlaps(Access {
                serial: i + 1,
                lo: a.hi,
                hi: a.hi + 2
            }));
            assert!(a.overlaps(Access {
                serial: i,
                lo: 0,
                hi: 0
            }));
        }
        assert_eq!(reads.items().len(), READ_LIMIT);
        assert!(
            reads
                .add(Access {
                    serial: 1000,
                    lo: 0,
                    hi: 0
                })
                .is_none()
        );
        assert_eq!(reads.add(Access::default()), Some(()));
    }

    #[test]
    fn face_budget_reserves_the_first_attachment_and_visibility_slot() {
        for i in 0..512 {
            let bpp = i % 81;
            let used = VISIBILITY_SLOTS + 1 - i % 19;
            let colors = (2..=8).filter(|n| bpp != 0 && n * bpp <= 64).count();
            let slots = if used >= VISIBILITY_SLOTS {
                7
            } else {
                VISIBILITY_SLOTS - used - 1
            };
            assert_eq!(join_limit(bpp, false, used), colors);
            assert_eq!(join_limit(bpp, true, used), colors.min(slots));
        }
    }

    #[test]
    fn widening_and_shadow_comparisons_bound_the_last_element() {
        let src: Vec<u8> = (0..=543u32).map(|i| i.wrapping_mul(53) as u8).collect();
        for n in 0..=512 {
            let input = &src[n % 31..n % 31 + n];
            let mut out = vec![MaybeUninit::new(u16::MAX); n + 1];
            widen(input, &mut out[..n]);
            for (i, &v) in input.iter().enumerate() {
                assert_eq!(unsafe { out[i].assume_init() }, u16::from(v));
            }
            assert_eq!(unsafe { out[n].assume_init() }, u16::MAX);
            assert_eq!(difference(input, input), None);
            if n > 0 {
                let mut other = input.to_vec();
                for byte in other.iter_mut().skip(n / 2).step_by(3) {
                    *byte ^= 1;
                }
                assert_eq!(
                    difference(input, &other),
                    Some((n / 2, (n - n / 2).div_ceil(3)))
                );
            }
        }
    }

    #[test]
    fn viewport_and_scissor_match_signed_clipping() {
        for i in 0..512i32 {
            let w = 1 + i as usize;
            let h = 512 - i as usize;
            let rect = [i - 256, 256 - i, 300, 300];
            let expected_width = (0..w as i32)
                .filter(|x| (rect[0]..rect[0] + 300).contains(x))
                .count();
            let expected_height = (0..h as i32)
                .filter(|y| (rect[1]..rect[1] + 300).contains(y))
                .count();
            let expected = (expected_width > 0 && expected_height > 0).then_some([
                rect[0].max(0) as usize,
                rect[1].max(0) as usize,
                expected_width,
                expected_height,
            ]);
            assert_eq!(clip(rect, w, h), expected);
            assert_eq!(
                viewport(None, true, 0, w, h),
                Some([0., h as f64, w as f64, -(h as f64), 0., 1.])
            );
            let vp = ([1., 2., i as f32, 7.], [0., 1.]);
            assert_eq!(
                viewport(Some(vp), true, 0x100, w, h),
                Some([1., 2., i as f64, 7., 0., 1.])
            );
            assert_eq!(
                viewport(Some(vp), false, 0x100, w, h),
                Some([1., 9., i as f64, -7., 0., 1.])
            );
            assert!(viewport(Some(vp), false, 0x200, w, h).is_none());
        }
        assert_eq!(clip([i32::MAX, 0, i32::MAX, 1], 2048, 1), None);
        assert_eq!(clip([1, 0, i32::MAX, 1], 2048, 1), Some([1, 0, 2047, 1]));
    }
}
