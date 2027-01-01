// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Interpret the host's recorded Vulkan streams. A submit owns the replay
//! state exclusively. Primary and secondary buffers and their descriptors
//! stay live until it finishes. The recorder bounds each indexed write.
//!
//! Keep command addresses intact. Indexed triangle fan jobs use the address
//! of the original draw to locate a conversion prepared earlier in the pass.
//! Only the host encoder callbacks change ARC-owned fields.

use std::{
    ffi::c_void,
    mem::{MaybeUninit, offset_of},
    ptr,
    sync::atomic::{AtomicU64, Ordering},
};

type Handle = *mut c_void;
type Input = *const c_void;
type Command = *const CommandBuffer;
type Descriptor = *const DescriptorSet;

unsafe extern "C" {
    fn feo_vk_pass_sets_state(op: u32) -> i32;
    fn feo_vk_pipe_primitive(topology: u32, fan: *mut i32) -> usize;
    fn feo_vk_fmt_has_depth(format: Input) -> i32;
    fn feo_vk_fmt_has_stencil(format: Input) -> i32;
}

unsafe extern "C-unwind" {
    fn feo_vk_replay_draw(state: *mut Replay, draw: *const Draw, indexed: i32, mode: u32);
    fn feo_vk_replay_finish(state: *mut Replay);
    fn feo_vk_replay_encode(state: *mut Replay, command: *const Header) -> i32;
    fn feo_vk_replay_clear(
        state: *mut Replay,
        command: *const ClearImage,
        level: u32,
        slice: u32,
        plane: u32,
        aspects: u32,
    );
}

#[repr(C)]
struct CommandBuffer {
    loader: Handle,
    pool: Handle,
    prev: Command,
    next: Command,
    buf: *const u8,
    len: usize,
}

#[repr(C)]
pub(crate) struct Header {
    pub(crate) op: u32,
    pub(crate) size: u32,
}

// Only these prefixes of the host-owned objects are read.
#[repr(C)]
struct Layout {
    refs: i32,
    count: u32,
    total: u32,
    dynamic: u32,
}

#[repr(C)]
struct DescriptorSet {
    layout: *const Layout,
    pool: Handle,
}

#[repr(C)]
pub(crate) struct QueryPool {
    pub(crate) kind: u32,
    pub(crate) count: u32,
    pub(crate) values: *mut AtomicU64,
    pub(crate) tickets: *mut AtomicU64,
}

#[repr(C)]
#[derive(Default)]
struct Binding {
    set: Descriptor,
    compat: u64,
    offsets: [u32; 16],
}

// Exact rs_t layout. Skip over the encoder, fan cache and render pass
// storage in place. These opaque regions include ARC references and padding.
#[repr(C)]
struct Replay {
    encoders: MaybeUninit<[u64; 4]>,
    cmd: *const Header,
    cmd_end: *const u8,
    fans: MaybeUninit<[u64; 6]>,
    pipe: Handle,
    applied: Handle,
    cpipe: Handle,
    targets: MaybeUninit<[u64; 3]>,
    sets: [Binding; 8],
    compute_sets: [Binding; 8],
    vb: [Handle; 14],
    vbo: [u64; 14],
    vbs: [u64; 14],
    stride_mask: u32,
    ib: Handle,
    ibo: u64,
    index_type: usize,
    index_size: u32,
    viewports: [[u32; 6]; 16],
    scissors: [[u32; 4]; 16],
    have_vp: u32,
    have_sc: u32,
    vp_count: u32,
    sc_count: u32,
    vp_dirty: i32,
    sc_dirty: i32,
    constants: [MaybeUninit<[u8; 256]>; 7],
    submission: *const u64,
    render_pass: MaybeUninit<[u64; 30]>,
    held: i32,
    join_state: MaybeUninit<[u32; 25]>,
    active_query: *const QueryPool,
    query_index: u32,
    stencil: [[u32; 2]; 3],
    stencil_set: [i32; 3],
    stencil_dirty: i32,
    blend: [u32; 4],
    bias: [u32; 3],
    bounds: [u32; 2],
    current_bounds: [u32; 2],
    have_blend: i32,
    have_bias: i32,
    have_bounds: i32,
    bounds_live: i32,
    dynamic_dirty: i32,
    cull: u32,
    winding: usize,
    primitive: usize,
    fan: i32,
    depth_test: i32,
    depth_write: i32,
    bounds_enable: i32,
    stencil_test: i32,
    compare: usize,
    stencil_ops: [[u32; 7]; 2],
    have_cull: i32,
    have_winding: i32,
    have_primitive: i32,
    have_depth_test: i32,
    have_depth_write: i32,
    have_compare: i32,
    have_bounds_enable: i32,
    have_stencil_test: i32,
    have_stencil_ops: [i32; 2],
    extended_dirty: i32,
    encoder_id: u64,
    vb_dirty: u32,
    resources_dirty: u32,
    constants_dirty: u32,
    encoder_settings: [i32; 4],
}

const _: () = {
    assert!(size_of::<Replay>() == 4920 && size_of::<Binding>() == 80);
    assert!(offset_of!(Replay, cmd) == 32 && offset_of!(Replay, pipe) == 96);
    assert!(offset_of!(Replay, sets) == 144 && offset_of!(Replay, compute_sets) == 784);
    assert!(offset_of!(Replay, vb) == 1424 && offset_of!(Replay, ib) == 1768);
    assert!(offset_of!(Replay, viewports) == 1796 && offset_of!(Replay, scissors) == 2180);
    assert!(offset_of!(Replay, constants) == 2460 && offset_of!(Replay, submission) == 4256);
    assert!(offset_of!(Replay, held) == 4504 && offset_of!(Replay, active_query) == 4608);
    assert!(offset_of!(Replay, stencil) == 4620 && offset_of!(Replay, blend) == 4660);
    assert!(offset_of!(Replay, cull) == 4724 && offset_of!(Replay, stencil_ops) == 4776);
    assert!(offset_of!(Replay, vb_dirty) == 4888);
    assert!(offset_of!(Sets, offsets) == 144 && offset_of!(VertexBuffers, mask) == 344);
    assert!(offset_of!(ClearImage, ranges) == 32 && offset_of!(Secondary, commands) == 8);
};

#[repr(C)]
struct Pipeline {
    pipe: Handle,
    compute: i32,
}

#[repr(C)]
pub(crate) struct Draw {
    pub(crate) count: u32,
    pub(crate) instances: u32,
    pub(crate) first: u32,
    pub(crate) offset: i32,
    pub(crate) first_instance: u32,
}

// Immutable fields in VkPipeline_T. ARC-managed shader and pipeline
// objects before the feature flags remain under host ownership.
#[repr(C)]
struct Stages {
    storage: MaybeUninit<[u64; 26]>,
    input_points: u32,
    geometry: u8,
}

unsafe fn draw(state: *mut Replay, body: *const u8, indexed: bool) {
    unsafe {
        let pipeline = (*state).pipe.cast::<Stages>();
        // Tessellation takes precedence over geometry. Both paths run
        // their own checks before considering zero counts.
        let mode = if !pipeline.is_null() && (*pipeline).input_points != 0 {
            1
        } else if !pipeline.is_null() && (*pipeline).geometry != 0 {
            2
        } else {
            0
        };
        let direct;
        let args = if indexed {
            // fan_indexed looks up the exact address in the recorded list.
            &*body.cast::<Draw>()
        } else {
            let [count, instances, first, first_instance] = *body.cast::<[u32; 4]>();
            direct = Draw {
                count,
                instances,
                first,
                offset: 0,
                first_instance,
            };
            &direct
        };
        if mode != 0 || (args.count != 0 && args.instances != 0) {
            feo_vk_replay_draw(state, args, i32::from(indexed), mode);
        }
    }
}

#[repr(C)]
struct Sets {
    first: u32,
    count: u32,
    dynamic_count: u32,
    compute: i32,
    sets: [MaybeUninit<Descriptor>; 8],
    compat: [u64; 8],
    offsets: [u32; 0],
}

#[repr(C)]
struct VertexBuffers {
    first: u32,
    count: u32,
    buffers: [MaybeUninit<Handle>; 14],
    offsets: [MaybeUninit<u64>; 14],
    strides: [MaybeUninit<u64>; 14],
    mask: u32,
}

#[repr(C)]
struct Index {
    buffer: Handle,
    offset: u64,
    ty: u32,
}

#[repr(C)]
struct Event {
    value: *const AtomicU64,
    set: i32,
}

#[repr(C)]
struct Secondary {
    count: u32,
    commands: [Command; 0],
}

#[repr(C)]
pub(crate) struct Query {
    pub(crate) pool: *const QueryPool,
    pub(crate) first: u32,
    pub(crate) count: u32,
    pub(crate) stage: u32,
}

#[repr(C)]
struct Extended {
    what: u32,
    a: u32,
    b: u32,
    c: u32,
    d: u32,
    e: u32,
}

impl Replay {
    unsafe fn invalidate_pushes(&mut self) {
        for binding in self.sets.iter_mut().chain(&mut self.compute_sets) {
            if !binding.set.is_null() && unsafe { (*binding.set).pool.is_null() } {
                *binding = Binding::default();
            }
        }
        self.resources_dirty = u32::MAX;
    }

    unsafe fn bind_sets(&mut self, cmd: *const Sets) {
        unsafe {
            let sets = if (*cmd).compute != 0 {
                &mut self.compute_sets
            } else {
                self.resources_dirty = u32::MAX;
                &mut self.sets
            };
            let first = (*cmd).first as usize;
            let count = ((*cmd).count as usize).min(8 - first);
            let offsets = (&raw const (*cmd).offsets).cast::<u32>();
            let first_set = (*cmd).sets[0].assume_init();
            let push = !first_set.is_null() && (*first_set).pool.is_null();
            let compat = &(*cmd).compat;
            // Incompatible push descriptors are disturbed by a rebind.
            // Preserve an ordinary pooled set across ordinary rebinds.
            let disturb = |old: &mut Binding, key: u64| {
                if old.set.is_null() || push || (*old.set).pool.is_null() {
                    old.set = ptr::null();
                    old.compat = key;
                }
            };
            for (old, &key) in sets[..first].iter_mut().zip(compat) {
                if old.compat != key {
                    disturb(old, key);
                }
            }
            let mut base = 0u32;
            for i in 0..count {
                let slot = first + i;
                if sets[slot].compat != 0 && sets[slot].compat != compat[slot] {
                    for (old, &key) in sets[slot + 1..].iter_mut().zip(&compat[slot + 1..]) {
                        disturb(old, key);
                    }
                }
                let set = (*cmd).sets[i].assume_init();
                let binding = &mut sets[slot];
                binding.set = set;
                binding.compat = compat[slot];
                if !set.is_null() {
                    let dynamic = (*(*set).layout).dynamic;
                    for j in 0..dynamic.min(16) {
                        let k = base.wrapping_add(j);
                        binding.offsets[j as usize] = if k < (*cmd).dynamic_count {
                            *offsets.add(k as usize)
                        } else {
                            0
                        };
                    }
                    // Offsets beyond the 16 cached slots still consume input.
                    base = base.wrapping_add(dynamic);
                }
            }
        }
    }

    unsafe fn vertices(&mut self, cmd: &VertexBuffers) {
        for i in 0..cmd.count as usize {
            let slot = cmd.first as usize + i;
            let bit = 1u32 << slot;
            let buffer = unsafe { cmd.buffers[i].assume_init() };
            let offset = unsafe { cmd.offsets[i].assume_init() };
            let mut dirty = self.vb[slot] != buffer || self.vbo[slot] != offset;
            self.vb[slot] = buffer;
            self.vbo[slot] = offset;
            if cmd.mask & (1 << i) != 0 {
                let stride = unsafe { cmd.strides[i].assume_init() };
                dirty |= self.stride_mask & bit == 0 || self.vbs[slot] != stride;
                self.vbs[slot] = stride;
                self.stride_mask |= bit;
            }
            if dirty {
                self.vb_dirty |= bit;
            }
        }
    }

    unsafe fn rectangles(&mut self, op: u32, body: *const u8) {
        unsafe {
            let [first, n] = *body.cast::<[u32; 2]>();
            let mask = ((1u32 << n) - 1) << first;
            let data = body.add(8);
            if op == VIEWPORT || op == VIEWPORT_COUNT {
                ptr::copy_nonoverlapping(
                    data.cast(),
                    self.viewports.as_mut_ptr().add(first as usize),
                    n as usize,
                );
                self.have_vp |= mask;
                if op == VIEWPORT_COUNT {
                    self.vp_count = n;
                }
                self.vp_dirty = 1;
            } else {
                ptr::copy_nonoverlapping(
                    data.cast(),
                    self.scissors.as_mut_ptr().add(first as usize),
                    n as usize,
                );
                self.have_sc |= mask;
                if op == SCISSOR_COUNT {
                    self.sc_count = n;
                }
                self.sc_dirty = 1;
            }
        }
    }

    unsafe fn push_constants(&mut self, body: *const u8) {
        // Vertex and tessellation-vertex share the Vulkan stage bit.
        const STAGES: [u32; 7] = [1, 16, 32, 1, 2, 4, 8];
        unsafe {
            let [offset, len, mask] = *body.cast::<[u32; 3]>();
            for (i, stage) in STAGES.into_iter().enumerate() {
                if mask & stage != 0 {
                    let dest = self.constants[i]
                        .as_mut_ptr()
                        .cast::<u8>()
                        .add(offset as usize);
                    ptr::copy_nonoverlapping(body.add(12), dest, len as usize);
                    self.constants_dirty |= 1 << i;
                }
            }
        }
    }

    fn dynamic(&mut self, [kind, a, b, c, d]: [u32; 5]) {
        // Use raw float bits throughout, retaining NaNs and signed zero.
        match kind {
            0 => {
                self.blend = [a, b, c, d];
                self.have_blend = 1;
            }
            1 => {
                self.bias = [a, b, c];
                self.have_bias = 1;
            }
            _ => {
                self.bounds = [a, b];
                self.have_bounds = 1;
            }
        }
        self.dynamic_dirty = 1;
    }

    fn stencil(&mut self, [kind, faces, value]: [u32; 3]) {
        let index = kind as usize;
        for (side, slot) in self.stencil[index].iter_mut().enumerate() {
            if faces & (1 << side) != 0 {
                *slot = value;
            }
        }
        self.stencil_set[index] = 1;
        self.stencil_dirty = 1;
    }

    fn extended(&mut self, x: &Extended) {
        const CULL: u32 = 1;
        const WIND: u32 = 2;
        const PRIMITIVE: u32 = 4;
        const DEPTH_TEST: u32 = 1 << 6;
        const DEPTH_WRITE: u32 = 1 << 7;
        const COMPARE: u32 = 1 << 8;
        const BOUNDS: u32 = 1 << 9;
        const STENCIL_TEST: u32 = 1 << 10;
        const STENCIL_OP: u32 = 1 << 11;
        let enabled = i32::from(x.a != 0);
        match x.what {
            CULL => {
                self.cull = x.a;
                self.have_cull = 1;
                self.extended_dirty = 1;
            }
            WIND => {
                // VK_FRONT_FACE_CLOCKWISE maps to MTLWindingClockwise.
                self.winding = usize::from(x.a != 1);
                self.have_winding = 1;
                self.extended_dirty = 1;
            }
            PRIMITIVE => {
                self.primitive = unsafe { feo_vk_pipe_primitive(x.a, &mut self.fan) };
                self.have_primitive = 1;
            }
            DEPTH_TEST => {
                self.depth_test = enabled;
                self.have_depth_test = 1;
                self.stencil_dirty = 1;
            }
            DEPTH_WRITE => {
                self.depth_write = enabled;
                self.have_depth_write = 1;
                self.stencil_dirty = 1;
            }
            COMPARE if x.a <= 7 => {
                self.compare = x.a as usize;
                self.have_compare = 1;
                self.stencil_dirty = 1;
            }
            BOUNDS => {
                self.bounds_enable = enabled;
                self.have_bounds_enable = 1;
            }
            STENCIL_TEST => {
                self.stencil_test = enabled;
                self.have_stencil_test = 1;
                self.stencil_dirty = 1;
            }
            STENCIL_OP if (x.b | x.c | x.d | x.e) <= 7 => {
                for side in 0..2 {
                    if x.a & (1 << side) != 0 {
                        self.stencil_ops[side][..4].copy_from_slice(&[x.b, x.c, x.d, x.e]);
                        self.have_stencil_ops[side] = 1;
                    }
                }
                self.stencil_dirty = 1;
            }
            _ => {}
        }
    }
}

const BEGIN_PASS: u32 = 1;
const PIPE: u32 = 4;
const SETS: u32 = 5;
const VERTEX: u32 = 6;
const INDEX: u32 = 7;
const VIEWPORT: u32 = 8;
const SCISSOR: u32 = 9;
const DRAW_INDEXED: u32 = 10;
const DRAW: u32 = 13;
const PUSH: u32 = 14;
const QUERY_RESET: u32 = 17;
const QUERY_END: u32 = 20;
const STENCIL: u32 = 22;
const DYNAMIC: u32 = 24;
const EVENT: u32 = 30;
const EXECUTE: u32 = 31;
const VIEWPORT_COUNT: u32 = 35;
const SCISSOR_COUNT: u32 = 36;
const EXTENDED: u32 = 37;

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_vk_replay_ops(state: *mut Replay, cb: Command) {
    unsafe {
        let previous = ((*state).cmd, (*state).cmd_end);
        let buffer = (*cb).buf;
        let len = (*cb).len;
        (*state).cmd_end = buffer.wrapping_add(len);
        let mut offset = 0;
        while offset < len {
            let header = buffer.add(offset).cast::<Header>();
            let op = (*header).op;
            let body = header.add(1).cast::<u8>();
            offset += (*header).size as usize;
            (*state).cmd = header;
            if (*state).held != 0 && op != BEGIN_PASS && feo_vk_pass_sets_state(op) == 0 {
                feo_vk_replay_finish(state);
            }
            match op {
                PIPE => {
                    let cmd = &*body.cast::<Pipeline>();
                    if cmd.compute != 0 {
                        (*state).cpipe = cmd.pipe;
                    } else {
                        (*state).pipe = cmd.pipe;
                    }
                }
                DRAW | DRAW_INDEXED => draw(state, body, op == DRAW_INDEXED),
                SETS => (*state).bind_sets(body.cast()),
                VERTEX => (*state).vertices(&*body.cast()),
                INDEX => {
                    let cmd = &*body.cast::<Index>();
                    (*state).ib = cmd.buffer;
                    (*state).ibo = cmd.offset;
                    (*state).index_type = usize::from(cmd.ty == 1);
                    (*state).index_size = if cmd.ty == 1 { 4 } else { 2 };
                }
                VIEWPORT | SCISSOR | VIEWPORT_COUNT | SCISSOR_COUNT => {
                    (*state).rectangles(op, body)
                }
                EXTENDED => (*state).extended(&*body.cast()),
                PUSH => (*state).push_constants(body),
                STENCIL => (*state).stencil(*body.cast()),
                DYNAMIC => (*state).dynamic(*body.cast()),
                EVENT => {
                    let event = &*body.cast::<Event>();
                    let ticket = if event.set != 0 {
                        *(*state).submission
                    } else {
                        u64::MAX
                    };
                    (*event.value).store(ticket, Ordering::SeqCst);
                }
                QUERY_RESET => {
                    let q = &*body.cast::<Query>();
                    if q.count == 0 {
                        continue;
                    }
                    let n = q.count.min((*q.pool).count.saturating_sub(q.first));
                    for i in 0..n {
                        (*(*q.pool).tickets.add((q.first + i) as usize))
                            .store(u64::MAX, Ordering::SeqCst);
                    }
                }
                EXECUTE => {
                    let cmd = body.cast::<Secondary>();
                    let commands = (&raw const (*cmd).commands).cast::<Command>();
                    (*state).invalidate_pushes();
                    for i in 0..(*cmd).count as usize {
                        let child = *commands.add(i);
                        if !child.is_null() {
                            feo_vk_replay_ops(state, child);
                            (*state).invalidate_pushes();
                        }
                    }
                }
                _ => {
                    if op == QUERY_END && !(*state).active_query.is_null() {
                        let tickets = (*(*state).active_query).tickets;
                        (*tickets.add((*state).query_index as usize))
                            .store(*(*state).submission, Ordering::SeqCst);
                        (*state).active_query = ptr::null();
                    }
                    // Unknown opcodes stop only the current buffer.
                    if feo_vk_replay_encode(state, header) == 0 {
                        break;
                    }
                }
            }
        }
        ((*state).cmd, (*state).cmd_end) = previous;
    }
}

#[repr(C)]
pub(crate) struct Image {
    pub(crate) texture: Handle,
    pub(crate) format: Input,
    pub(crate) vk_format: u32,
    pub(crate) kind: u32,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) depth: u32,
    pub(crate) mips: u32,
    pub(crate) layers: u32,
}

#[repr(C)]
pub(crate) struct ClearImage {
    pub(crate) image: *const Image,
    pub(crate) depth_stencil: i32,
    pub(crate) value: MaybeUninit<[u32; 4]>,
    pub(crate) count: u32,
    pub(crate) ranges: [[u32; 5]; 0],
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_vk_replay_clear_ranges(state: *mut Replay, cmd: *const ClearImage) {
    const COLOR: u32 = 1;
    const DEPTH: u32 = 2;
    const STENCIL: u32 = 4;
    const IMAGE_3D: u32 = 2;
    unsafe {
        let image = (*cmd).image;
        let volume = (*image).kind == IMAGE_3D;
        let supported = if (*cmd).depth_stencil != 0 {
            (u32::from(feo_vk_fmt_has_depth((*image).format) != 0) * DEPTH)
                | (u32::from(feo_vk_fmt_has_stencil((*image).format) != 0) * STENCIL)
        } else {
            COLOR
        };
        let ranges = (&raw const (*cmd).ranges).cast::<[u32; 5]>();
        for i in 0..(*cmd).count as usize {
            let [aspects, mip, levels, base, layers] = *ranges.add(i);
            let active = if supported == COLOR {
                COLOR
            } else {
                supported & aspects
            };
            if active == 0 {
                continue;
            }
            let levels = levels.min((*image).mips.saturating_sub(mip));
            let layers = layers.min((*image).layers.saturating_sub(base));
            for level in mip..mip + levels {
                let planes = if volume {
                    (*image).depth.checked_shr(level).unwrap_or(0).max(1)
                } else {
                    layers
                };
                for i in 0..planes {
                    let (slice, plane) = if volume { (0, i) } else { (base + i, 0) };
                    feo_vk_replay_clear(state, cmd, level, slice, plane, active);
                }
            }
        }
    }
}
