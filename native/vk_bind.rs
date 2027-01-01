// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Shader resource binding during Vulkan replay. The host serializes replay
//! and owns the pipelines, sets and encoders. Arguments borrow descriptor
//! objects until the strong keep array takes ownership on successful encode.
//! The device and transient allocation arena remain private to the host.
use crate::vk_table::{ShaderInfo, ShaderResource};
use std::{
    ffi::{c_char, c_void},
    mem::{MaybeUninit, offset_of},
    ptr::{self, null_mut},
    slice,
    sync::{
        OnceLock,
        atomic::{AtomicBool, AtomicI32, Ordering},
    },
};

type Id = *mut c_void;
type Input = *const c_void;
const STAGES: usize = 7;
const FRAGMENT: i32 = 1;
const COMPUTE: i32 = 2;
const TESS_VERTEX: i32 = 3;
const TESS_CONTROL: i32 = 4;
const GEOMETRY: i32 = 6;
const VERTEX_STAGE: usize = 1;
const FRAGMENT_STAGE: usize = 2;
const MESH_STAGE: usize = 16;
const READ: usize = 1;
const WRITE: usize = 2;
const TEXTURE_WRITE: usize = 2;

#[link(name = "objc")]
unsafe extern "C" {
    fn objc_msgSend();
    fn objc_getClass(name: *const c_char) -> Id;
    fn sel_registerName(name: *const c_char) -> Id;
    fn objc_storeStrong(slot: *mut Id, object: Id);
    fn objc_release(object: Id);
    fn realloc(p: Id, n: usize) -> Id;
    fn free(p: Id);
    fn dm_log(fmt: *const c_char, ...);
    fn snprintf(buf: *mut c_char, n: usize, fmt: *const c_char, ...) -> i32;
}

unsafe extern "C-unwind" {
    fn feo_vk_ab_backing(arg: *mut Argument, length: usize, arena: i32);
}

// A selector is interned for the life of the process. Avoid a lookup for
// every array element, especially on the direct binding path.
macro_rules! sel {
    ($name:literal) => {{
        static SELECTOR: OnceLock<usize> = OnceLock::new();
        *SELECTOR.get_or_init(|| sel_registerName($name.as_ptr()) as usize) as Id
    }};
}

// Apple silicon uses distinct calling conventions for varargs. Cast each
// message to its actual non-variadic Metal or Foundation method signature.
macro_rules! send {
    ($obj:expr, $selector:expr $(, $ty:ty => $arg:expr)*; $ret:ty) => {{
        let call: unsafe extern "C-unwind" fn(Id, Id $(, $ty)*) -> $ret =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        call($obj, $selector $(, $arg)*)
    }};
}

macro_rules! red_once {
    ($message:literal $(, $arg:expr)* $(,)?) => {{
        static REPORTED: AtomicBool = AtomicBool::new(false);
        if !REPORTED.swap(true, Ordering::Relaxed) {
            dm_log($message.as_ptr() $(, $arg)*);
        }
    }};
}

#[repr(C)]
struct Binding {
    binding: u32,
    count: u32,
    base: u32,
    ty: u32,
    flags: u32,
    dynamic: i32,
    immutable: i32,
}

#[repr(C)]
struct Layout {
    refs: AtomicI32,
    count: u32,
    total: u32,
    dynamic: u32,
    flags: u32,
    key: u64,
    bindings: [Binding; 64],
    index: [i8; 128],
    immutable: *mut Id,
}

impl Layout {
    fn find(&self, binding: u16) -> Option<&Binding> {
        let index = *self.index.get(binding as usize)?;
        self.bindings.get(index as usize)
    }
}

#[repr(C)]
struct Descriptor {
    buffer: Id,
    offset: u64,
    texture: Id,
    sampler: Id,
}

#[repr(C)]
struct Set {
    layout: *const Layout,
    pool: Id,
    prev: Id,
    next: Id,
    descriptors: *const Descriptor,
    generation: u64,
}

#[repr(C)]
struct BoundSet {
    set: *const Set,
    compat: u64,
    offsets: [u32; 16],
}

#[repr(C)]
pub(crate) struct Argument {
    slot: u8,
    set: u8,
    encoder: Id,
    source: *const Set,
    generation: u64,
    encoder_id: u64,
    pub(crate) serial: u64,
    pub(crate) buffer: Id,
    pub(crate) offset: usize,
    keep: Id,
    resources: [*mut Id; 2],
    counts: [u32; 2],
    capacities: [u32; 2],
}

// The rest of both host objects is private. The adapter checks these
// offsets in the compiled renderer, including the stage and array sizes.
#[repr(C)]
struct Pipeline {
    shaders: [MaybeUninit<u8>; 216],
    push_size: u32,
    set_count: u32,
    layouts: [*const Layout; 8],
    compat: [u64; 8],
    state: [MaybeUninit<u8>; 288],
    args: [[Argument; 2]; STAGES],
    counts: [i32; STAGES],
    depth: [MaybeUninit<u8>; 108],
}

#[repr(C)]
struct Replay {
    command: Id,
    render: Id,
    blit: Id,
    compute: Id,
    draw: [MaybeUninit<u8>; 112],
    graphics_sets: [BoundSet; 8],
    compute_sets: [BoundSet; 8],
    geometry: [MaybeUninit<u8>; 1036],
    push: [[u8; 256]; STAGES],
    submit: *const u64, // subq_t begins with the submission serial
    render_state: [MaybeUninit<u8>; 616],
    encoder_id: u64,
    dirty: [MaybeUninit<u8>; 32],
}

const _: () = {
    assert!(size_of::<Layout>() == 1960 && offset_of!(Layout, index) == 1824);
    assert!(size_of::<Set>() == 48 && size_of::<Descriptor>() == 32);
    assert!(size_of::<Argument>() == 104 && offset_of!(Argument, resources) == 72);
    assert!(offset_of!(Argument, buffer) == 48 && size_of::<BoundSet>() == 80);
    assert!(size_of::<Pipeline>() == 2232 && offset_of!(Pipeline, args) == 640);
    assert!(offset_of!(Pipeline, counts) == 2096 && offset_of!(Pipeline, compat) == 288);
    assert!(offset_of!(Replay, render) == 8 && offset_of!(Replay, compute) == 24);
    assert!(offset_of!(Replay, graphics_sets) == 144 && offset_of!(Replay, compute_sets) == 784);
    assert!(offset_of!(Replay, push) == 2460 && offset_of!(Replay, submit) == 4256);
    assert!(offset_of!(Replay, encoder_id) == 4880 && size_of::<Replay>() == 4920);
};

unsafe fn resources(shader: &ShaderInfo) -> &[ShaderResource] {
    if shader.nres <= 0 {
        return &[];
    }
    unsafe { slice::from_raw_parts(shader.res, shader.nres as usize) }
}

fn argument(kind: u8) -> bool {
    matches!(kind, b'U' | b'B' | b'T' | b'S')
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_argbuf_ok(shader: *const ShaderInfo, tier: usize) -> i32 {
    unsafe {
        if tier != 1
            && let Some(si) = shader.as_ref()
            && resources(si).iter().any(|r| argument(r.kind))
        {
            red_once!(
                c"[dm] [vk] [RED] shader %s: argument buffers require Metal Tier2 (device %s)",
                si.key.as_ptr(),
                c"Tier1".as_ptr()
            );
            return 0;
        }
    }
    1
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_vk_ab_init(
    p: *mut Pipeline,
    stage: i32,
    function: Id,
    shader: *const ShaderInfo,
) -> i32 {
    unsafe {
        if function.is_null() || shader.is_null() {
            return 1;
        }
        let si = &*shader;
        let args = &mut (*p).args[stage as usize];
        let count = &mut (*p).counts[stage as usize];
        for r in resources(si) {
            let n = *count as usize;
            if !argument(r.kind) || args[..n].iter().any(|a| a.slot == r.slot) {
                continue;
            }
            let Some(a) = args.get_mut(n) else {
                red_once!(
                    c"[dm] [vk] [RED] shader %s: more than 2 argument buffers",
                    si.key.as_ptr()
                );
                return 0;
            };
            a.slot = r.slot;
            a.set = r.set;
            // newArgumentEncoder returns +1. Transfer that reference into
            // the strong slot, releasing any previous value exactly once.
            let encoder = send!(function, sel!(c"newArgumentEncoderWithBufferIndex:"), usize => r.slot as usize; Id);
            objc_release(std::mem::replace(&mut a.encoder, encoder));
            if encoder.is_null() {
                red_once!(
                    c"[dm] [vk] [RED] shader %s: no argument encoder for buffer %u",
                    si.key.as_ptr(),
                    r.slot as u32
                );
                return 0;
            }
            *count += 1;
        }
    }
    1
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_ab_free(p: *mut Pipeline) {
    unsafe {
        for a in (*p).args.iter_mut().flatten() {
            objc_storeStrong(&mut a.encoder, null_mut());
            objc_storeStrong(&mut a.buffer, null_mut());
            objc_storeStrong(&mut a.keep, null_mut());
            for list in &mut a.resources {
                free((*list).cast());
                *list = null_mut();
            }
            a.capacities = [0; 2];
            a.counts = [0; 2];
            a.offset = 0;
            a.serial = 0;
        }
    }
}

struct Encoder {
    object: Id,
    stage: usize, // zero for compute, otherwise a Metal render stage bit
}

impl Replay {
    fn encoder(&self, stage: i32) -> Encoder {
        match stage {
            COMPUTE | TESS_VERTEX | TESS_CONTROL => Encoder {
                object: self.compute,
                stage: 0,
            },
            FRAGMENT => Encoder {
                object: self.render,
                stage: FRAGMENT_STAGE,
            },
            GEOMETRY => Encoder {
                object: self.render,
                stage: MESH_STAGE,
            },
            _ => Encoder {
                object: self.render,
                stage: VERTEX_STAGE,
            },
        }
    }

    // The tessellation kernels use a compute encoder but graphics descriptors.
    fn sets(&self, stage: i32) -> &[BoundSet; 8] {
        if stage == COMPUTE {
            &self.compute_sets
        } else {
            &self.graphics_sets
        }
    }
}

impl Encoder {
    unsafe fn buffer(&self, buffer: Id, offset: usize, slot: usize) {
        unsafe {
            let method = match self.stage {
                0 => sel!(c"setBuffer:offset:atIndex:"),
                FRAGMENT_STAGE => sel!(c"setFragmentBuffer:offset:atIndex:"),
                MESH_STAGE => sel!(c"setMeshBuffer:offset:atIndex:"),
                _ => sel!(c"setVertexBuffer:offset:atIndex:"),
            };
            send!(self.object, method, Id => buffer, usize => offset, usize => slot; ());
        }
    }

    unsafe fn texture(&self, texture: Id, slot: usize) {
        unsafe {
            let method = match self.stage {
                0 => sel!(c"setTexture:atIndex:"),
                FRAGMENT_STAGE => sel!(c"setFragmentTexture:atIndex:"),
                MESH_STAGE => sel!(c"setMeshTexture:atIndex:"),
                _ => sel!(c"setVertexTexture:atIndex:"),
            };
            send!(self.object, method, Id => texture, usize => slot; ());
        }
    }

    unsafe fn sampler(&self, state: Id, slot: usize) {
        unsafe {
            let method = match self.stage {
                0 => sel!(c"setSamplerState:atIndex:"),
                FRAGMENT_STAGE => sel!(c"setFragmentSamplerState:atIndex:"),
                MESH_STAGE => sel!(c"setMeshSamplerState:atIndex:"),
                _ => sel!(c"setVertexSamplerState:atIndex:"),
            };
            send!(self.object, method, Id => state, usize => slot; ());
        }
    }

    unsafe fn bytes(&self, data: Input, length: usize, slot: usize) {
        unsafe {
            let method = match self.stage {
                0 => sel!(c"setBytes:length:atIndex:"),
                FRAGMENT_STAGE => sel!(c"setFragmentBytes:length:atIndex:"),
                MESH_STAGE => sel!(c"setMeshBytes:length:atIndex:"),
                _ => sel!(c"setVertexBytes:length:atIndex:"),
            };
            send!(self.object, method, Input => data, usize => length, usize => slot; ());
        }
    }

    unsafe fn resident(&self, arg: &Argument) {
        unsafe {
            for (i, usage) in [READ, READ | WRITE].into_iter().enumerate() {
                let n = arg.counts[i] as usize;
                if n == 0 {
                    continue;
                }
                if self.stage == 0 {
                    send!(self.object, sel!(c"useResources:count:usage:"), *const Id => arg.resources[i],
                        usize => n, usize => usage; ());
                } else {
                    send!(self.object, sel!(c"useResources:count:usage:stages:"), *const Id => arg.resources[i],
                        usize => n, usize => usage, usize => self.stage; ());
                }
            }
        }
    }
}

unsafe fn bound_set(sets: &[BoundSet; 8], p: *const Pipeline, index: u8) -> Option<&Set> {
    let slot = sets.get(index as usize)?;
    let set = unsafe { slot.set.as_ref()? };
    if set.pool.is_null() && (p.is_null() || slot.compat != unsafe { (*p).compat[index as usize] })
    {
        return None;
    }
    Some(set)
}

#[cold]
unsafe fn missing_binding(
    si: &ShaderInfo,
    r: &ShaderResource,
    layout: &Layout,
    p: *const Pipeline,
) {
    static REPORTED: AtomicBool = AtomicBool::new(false);
    if REPORTED.swap(true, Ordering::Relaxed) {
        return;
    }
    unsafe {
        let mut have = [0i8; 256];
        let mut used = 0;
        for b in &layout.bindings[..layout.count as usize] {
            if used + 8 >= have.len() {
                break;
            }
            used += snprintf(
                have.as_mut_ptr().add(used),
                have.len() - used,
                c" %u".as_ptr(),
                b.binding,
            ) as usize;
        }
        let expected = if !p.is_null() && (r.set as u32) < (*p).set_count {
            (*p).layouts[r.set as usize]
        } else {
            ptr::null()
        };
        let hint = if expected
            .as_ref()
            .is_some_and(|l| l.find(r.binding).is_some())
        {
            c", which has this binding: the set was not rebound with the pipeline"
        } else {
            c""
        };
        dm_log(c"[dm] [vk] [RED] shader %s: %u.%u is not in the bound set's layout %p (it has:%s); the pipeline layout's set %u is %p%s".as_ptr(),
            si.key.as_ptr(), r.set as u32, r.binding as u32, ptr::from_ref(layout), have.as_ptr(), r.set as u32, expected, hint.as_ptr());
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_vk_bind_res(state: Id, pipeline: Id, shader: Input, stage: i32) {
    unsafe {
        let Some(si) = shader.cast::<ShaderInfo>().as_ref() else {
            return;
        };
        let replay = &*state.cast::<Replay>();
        let p = pipeline.cast::<Pipeline>();
        let sets = replay.sets(stage);
        let encoder = replay.encoder(stage);
        for r in resources(si) {
            if !matches!(r.kind, b'u' | b'b' | b't' | b'c' | b's') {
                continue;
            }
            let Some(set) = bound_set(sets, p, r.set) else {
                red_once!(
                    c"[dm] [vk] [RED] shader %s: set %u is not bound",
                    si.key.as_ptr(),
                    r.set as u32
                );
                continue;
            };
            let layout = &*set.layout;
            let Some(b) = layout.find(r.binding).filter(|b| b.count != 0) else {
                missing_binding(si, r, layout, p);
                continue;
            };
            for k in 0..b.count.min(r.count.into()) {
                let e = &*set.descriptors.add((b.base + k) as usize);
                let slot = r.slot as usize + k as usize;
                match r.kind {
                    b'u' | b'b' => {
                        if e.buffer.is_null() {
                            red_once!(
                                c"[dm] [vk] [RED] shader %s: buffer %u.%u[%u] is empty",
                                si.key.as_ptr(),
                                r.set as u32,
                                r.binding as u32,
                                k
                            );
                            continue;
                        }
                        let mut offset = e.offset;
                        let dynamic = (b.dynamic as u32).wrapping_add(k);
                        if b.dynamic >= 0 && dynamic < 16 {
                            offset = offset.wrapping_add(
                                sets[r.set as usize].offsets[dynamic as usize].into(),
                            );
                        }
                        encoder.buffer(e.buffer, offset as usize, slot);
                    }
                    b't' | b'c' => {
                        if e.texture.is_null() {
                            red_once!(
                                c"[dm] [vk] [RED] shader %s: texture %u.%u[%u] is empty",
                                si.key.as_ptr(),
                                r.set as u32,
                                r.binding as u32,
                                k
                            );
                            continue;
                        }
                        encoder.texture(e.texture, slot);
                        if r.kind == b'c' && !e.sampler.is_null() {
                            encoder.sampler(send!(e.sampler, sel!(c"state"); Id), slot);
                        }
                    }
                    _ => {
                        let sampler = send!(e.sampler, sel!(c"state"); Id);
                        if sampler.is_null() {
                            red_once!(
                                c"[dm] [vk] [RED] shader %s: sampler %u.%u[%u] is empty",
                                si.key.as_ptr(),
                                r.set as u32,
                                r.binding as u32,
                                k
                            );
                        } else {
                            encoder.sampler(sampler, slot);
                        }
                    }
                }
            }
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_vk_bind_push(state: Id, pipeline: Id, shader: Input, stage: i32) {
    unsafe {
        let Some(si) = shader.cast::<ShaderInfo>().as_ref() else {
            return;
        };
        let replay = &*state.cast::<Replay>();
        for r in resources(si) {
            if r.kind == b'p' {
                let size = (*pipeline.cast::<Pipeline>())
                    .push_size
                    .max(16)
                    .next_multiple_of(16);
                replay.encoder(stage).bytes(
                    replay.push[stage as usize].as_ptr().cast(),
                    size as usize,
                    r.slot as usize,
                );
            }
        }
    }
}

// Most shaders fit the inline list. Keep unique wrapper references in
// first-use order, spilling only entries beyond the first 64.
struct Samplers {
    inline: [Id; 64],
    len: usize,
    extra: Vec<Id>,
}

impl Samplers {
    fn new() -> Self {
        Self {
            inline: [null_mut(); 64],
            len: 0,
            extra: Vec::new(),
        }
    }

    fn add(&mut self, wrapper: Id) {
        if self.inline[..self.len].contains(&wrapper) {
            return;
        }
        if self.len < self.inline.len() {
            self.inline[self.len] = wrapper;
            self.len += 1;
        } else if !self.extra.contains(&wrapper) {
            let capacity = self.extra.capacity();
            if self.extra.len() == capacity
                && self.extra.try_reserve_exact(capacity.max(64)).is_err()
            {
                out_of_memory();
            }
            self.extra.push(wrapper);
        }
    }
}

#[cold]
fn out_of_memory() -> ! {
    unsafe { dm_log(c"[dm] FATAL [vk] out of memory".as_ptr()) };
    std::process::abort()
}

impl Argument {
    // Cached arrays are reused after re-encoding. The two access classes
    // deduplicate independently, matching Metal's residency declarations.
    unsafe fn add(&mut self, resource: Id, write: bool) {
        let i = usize::from(write);
        let count = self.counts[i] as usize;
        let list = self.resources[i];
        unsafe {
            if count != 0 && slice::from_raw_parts(list, count).contains(&resource) {
                return;
            }
            if self.counts[i] == self.capacities[i] {
                let capacity = self.capacities[i]
                    .checked_mul(2)
                    .unwrap_or_else(|| out_of_memory())
                    .max(16);
                let next = realloc(list.cast(), capacity as usize * size_of::<Id>());
                if next.is_null() {
                    out_of_memory();
                }
                self.resources[i] = next.cast();
                self.capacities[i] = capacity;
            }
            self.resources[i].add(count).write(resource);
            self.counts[i] += 1;
        }
    }

    unsafe fn retain_objects(&mut self, samplers: &Samplers) {
        let total =
            self.counts[0] as usize + self.counts[1] as usize + samplers.len + samplers.extra.len();
        unsafe {
            if total == 0 {
                objc_storeStrong(&mut self.keep, null_mut());
                return;
            }
            let class = objc_getClass(c"NSMutableArray".as_ptr());
            // Transfer an owned array into the strong slot. An autoreleased
            // array would keep every superseded set alive until pool drain.
            let storage = send!(class, sel!(c"alloc"); Id);
            let keep = send!(storage, sel!(c"initWithCapacity:"), usize => total; Id);
            let append = sel!(c"addObject:");
            for i in 0..2 {
                for k in 0..self.counts[i] as usize {
                    send!(keep, append, Id => *self.resources[i].add(k); ());
                }
            }
            for &sampler in samplers.inline[..samplers.len]
                .iter()
                .chain(&samplers.extra)
            {
                send!(keep, append, Id => sampler; ());
            }
            objc_release(std::mem::replace(&mut self.keep, keep));
        }
    }

    unsafe fn invalidate(&mut self) {
        self.source = ptr::null();
        self.generation = 0;
        self.serial = 0;
        self.counts = [0; 2];
        unsafe {
            objc_storeStrong(&mut self.buffer, null_mut());
            objc_storeStrong(&mut self.keep, null_mut());
        }
    }

    unsafe fn encode(
        &mut self,
        replay: Option<&Replay>,
        set: &Set,
        si: &ShaderInfo,
        generation: u64,
    ) -> bool {
        unsafe {
            let length = send!(self.encoder, sel!(c"encodedLength"); usize) as u32;
            let transient = replay.filter(|_| set.pool.is_null());
            self.serial = transient.map_or(0, |s| *s.submit);
            if transient.is_none() {
                self.offset = 0;
            }
            feo_vk_ab_backing(self, length.max(16) as usize, transient.is_some().into());
            if self.buffer.is_null() {
                self.invalidate();
                red_once!(
                    c"[dm] [vk] [RED] cannot allocate an argument buffer for shader %s",
                    si.key.as_ptr()
                );
                return false;
            }
            send!(self.encoder, sel!(c"setArgumentBuffer:offset:"), Id => self.buffer, usize => self.offset; ());
            self.counts = [0; 2];
            let mut samplers = Samplers::new();
            let layout = &*set.layout;
            for r in resources(si) {
                if !argument(r.kind) || r.slot != self.slot {
                    continue;
                }
                let Some(binding) = layout.find(r.binding).filter(|b| b.count > 0) else {
                    red_once!(c"[dm] [vk] [RED] shader %s: argument buffer member %u.%u is not in the bound set's layout",
                        si.key.as_ptr(), r.set as u32, r.binding as u32);
                    continue;
                };
                for k in 0..binding.count.min(r.count.into()) {
                    let e = &*set.descriptors.add((binding.base + k) as usize);
                    let member = r.arg_id as usize + k as usize;
                    match r.kind {
                        b'T' => {
                            send!(self.encoder, sel!(c"setTexture:atIndex:"), Id => e.texture, usize => member; ());
                            if !e.texture.is_null() {
                                let usage = send!(e.texture, sel!(c"usage"); usize);
                                self.add(e.texture, usage & TEXTURE_WRITE != 0);
                            }
                        }
                        b'S' => {
                            let state = send!(e.sampler, sel!(c"argumentSampler"); Id);
                            if !e.sampler.is_null() {
                                if state.is_null() {
                                    self.invalidate();
                                    return false;
                                }
                                samplers.add(e.sampler);
                            }
                            send!(self.encoder, sel!(c"setSamplerState:atIndex:"), Id => state, usize => member; ());
                        }
                        _ => {
                            // For U and B the shader applies the dynamic offset.
                            send!(self.encoder, sel!(c"setBuffer:offset:atIndex:"), Id => e.buffer, usize => e.offset as usize, usize => member; ());
                            if !e.buffer.is_null() {
                                self.add(e.buffer, r.kind == b'B');
                            }
                        }
                    }
                }
            }
            self.retain_objects(&samplers);
            self.source = set;
            self.generation = generation;
            self.encoder_id = 0;
            true
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_vk_ab_encode(
    a: *mut Argument,
    set: *const Set,
    shader: *const ShaderInfo,
    generation: u64,
) -> i32 {
    unsafe { (*a).encode(None, &*set, &*shader, generation).into() }
}

unsafe fn bind_offsets(encoder: &Encoder, sets: &[BoundSet; 8], shader: &ShaderInfo) {
    let mut offsets = [0u32; 32];
    let mut slot = None;
    let mut len = 1;
    unsafe {
        for r in resources(shader) {
            if r.kind == b'q' {
                slot = Some(r.slot as usize);
                continue;
            }
            let i = r.slot as usize;
            if r.kind != b'o' || i >= offsets.len() {
                continue;
            }
            len = len.max(i + 1);
            if let Some(bound) = sets.get(r.set as usize)
                && let Some(set) = bound.set.as_ref()
                && let Some(binding) = (*set.layout).find(r.binding)
                && let Some(&offset) = bound.offsets.get(binding.dynamic as usize)
            {
                offsets[i] = offset;
            }
        }
        if let Some(slot) = slot {
            encoder.bytes(
                offsets.as_ptr().cast(),
                (len * 4).next_multiple_of(16),
                slot,
            );
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_vk_bind_args(
    state: Id,
    pipeline: Id,
    shader: Input,
    stage: i32,
) -> i32 {
    unsafe {
        let Some(si) = shader.cast::<ShaderInfo>().as_ref() else {
            return 1;
        };
        let p = pipeline.cast::<Pipeline>();
        let count = (*p).counts[stage as usize];
        if count == 0 {
            return 1;
        }
        let replay = &*state.cast::<Replay>();
        let sets = replay.sets(stage);
        let encoder = replay.encoder(stage);
        for k in 0..count as usize {
            let a = &mut (*p).args[stage as usize][k];
            let Some(set) = bound_set(sets, p, a.set) else {
                red_once!(
                    c"[dm] [vk] [RED] shader %s: set %u (an argument buffer) is not bound",
                    si.key.as_ptr(),
                    a.set as u32
                );
                return 0;
            };
            // Sample the generation once. Recycled handles also get a new
            // generation. Arena-backed buffers additionally expire on submit.
            let generation = set.generation;
            let stale = !ptr::eq(a.source, set)
                || a.generation != generation
                || a.buffer.is_null()
                || (a.serial != 0 && a.serial != *replay.submit);
            if stale && !a.encode(Some(replay), set, si, generation) {
                return 0;
            }
            encoder.buffer(a.buffer, a.offset, a.slot.into());
            if a.encoder_id != replay.encoder_id {
                a.encoder_id = replay.encoder_id;
                encoder.resident(a);
            }
        }
        bind_offsets(&encoder, sets, si);
        1
    }
}
