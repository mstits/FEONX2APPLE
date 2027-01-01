// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! NVN command recording for state objects, vertex layouts, descriptor
//! bindings and push constants. The allocator can enter guest code to get
//! more command memory. Never borrow guest arrays across that call.
use core::{
    ffi::{CStr, c_char, c_void},
    ptr,
    sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed},
};

type Cmd = *mut c_void;

unsafe extern "C" {
    fn dm_log(format: *const c_char, ...);
    fn feo_nvn_commands_alloc(c: Cmd, op: u32, size: u32) -> *mut u8;
    fn feo_nvn_commands_compact() -> i32;
    fn own_prog_record(program: *const c_void) -> *const c_void;
}

// nvn_obj.h. Both forms include the same 8-byte header. Compact records
// use its upper 24 opcode bits for arguments.
#[derive(Clone, Copy)]
#[repr(u32)]
enum Op {
    Program = 14,
    State = 15,
    Attribute = 16,
    Stream = 17,
    Vertex = 18,
    Uniform = 19,
    Storage = 20,
    Texture = 21,
    Sampler = 22,
    Image = 35,
    TextureOne = 47,
    UniformSmall = 49,
    VertexOne = 50,
    Push = 53,
    CompactHandles = 0x88,
    CompactBuffers = 0x89,
    CompactVertex = 0x8a,
    CompactAttribute = 0x8b,
    CompactStream = 0x8c,
    CompactUniform = 0x8d,
    CompactState = 0x8e,
    CompactState8 = 0x8f,
}

#[inline]
fn compact() -> bool {
    unsafe { feo_nvn_commands_compact() != 0 }
}

// All payload sizes are bounded by the replay tables below. Each record
// writes every field. Clear just the alignment tail in reused guest memory.
#[inline]
unsafe fn reserve(c: Cmd, op: Op, args: u32, bytes: usize) -> *mut u8 {
    let padded = bytes.next_multiple_of(8);
    let p = unsafe { feo_nvn_commands_alloc(c, op as u32 | args << 8, (padded + 8) as u32) };
    if padded != bytes {
        unsafe { p.add(bytes).write_bytes(0, padded - bytes) };
    }
    p
}

#[inline]
unsafe fn put<T: Copy>(p: *mut u8, offset: usize, value: T) {
    unsafe { p.add(offset).cast::<T>().write_unaligned(value) };
}

#[inline]
unsafe fn copy(p: *mut u8, src: *const u8, bytes: usize) {
    if bytes != 0 {
        unsafe { ptr::copy_nonoverlapping(src, p, bytes) };
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferBindProgram(c: Cmd, program: *const c_void, stages: i32) {
    unsafe {
        let p = reserve(c, Op::Program, 0, 12);
        let owned = own_prog_record(program);
        put(p, 0, owned);
        put(p, 8, stages);
    }
}

// Only the state object's active prefix is recorded. A small four-byte
// state lives entirely in the header. Eight-byte states omit the kind word.
#[inline]
unsafe fn state(c: Cmd, kind: u32, bytes: usize, data: *const u8) {
    unsafe {
        if compact() {
            if bytes == 4 {
                let bits = data.cast::<u32>().read_unaligned();
                if bits < 1 << 21 {
                    reserve(c, Op::CompactState, kind | bits << 3, 0);
                    return;
                }
            } else if bytes == 8 {
                copy(reserve(c, Op::CompactState8, kind, 8), data, 8);
                return;
            }
        }
        let p = reserve(c, Op::State, 0, 4 + bytes);
        put(p, 0, kind);
        copy(p.add(4), data, bytes);
    }
}

macro_rules! state_binding {
    ($name:ident, $kind:literal, $size:literal) => {
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $name(c: Cmd, data: *const u8) {
            unsafe { state(c, $kind, $size, data) };
        }
    };
}
state_binding!(h_nvnCommandBufferBindBlendState, 0, 8);
state_binding!(h_nvnCommandBufferBindColorState, 1, 4);
state_binding!(h_nvnCommandBufferBindChannelMaskState, 2, 4);
state_binding!(h_nvnCommandBufferBindMultisampleState, 3, 10);
state_binding!(h_nvnCommandBufferBindPolygonState, 4, 4);
state_binding!(h_nvnCommandBufferBindDepthStencilState, 5, 8);

#[inline]
unsafe fn vertex_state(c: Cmd, n: i32, src: *const u8, attribute: bool) {
    let (stride, op, packed, error) = if attribute {
        (
            4,
            Op::Attribute,
            Op::CompactAttribute,
            c"[dm] [RED] BindVertexAttribState n=%d",
        )
    } else {
        (
            8,
            Op::Stream,
            Op::CompactStream,
            c"[dm] [RED] BindVertexStreamState n=%d",
        )
    };
    // NVN2 permits 32 attributes but still only 16 streams.
    if n < 0 || n > 128 / stride {
        unsafe { dm_log(error.as_ptr(), n) };
        return;
    }
    let bytes = (stride * n) as usize;
    unsafe {
        let dst = if compact() {
            reserve(c, packed, n as u32, bytes)
        } else {
            let p = reserve(c, op, 0, 8 + bytes);
            put(p, 0, [0, n]);
            p.add(8)
        };
        copy(dst, src, bytes);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferBindVertexAttribState(c: Cmd, n: i32, data: *const u8) {
    unsafe { vertex_state(c, n, data, true) };
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferBindVertexStreamState(c: Cmd, n: i32, data: *const u8) {
    unsafe { vertex_state(c, n, data, false) };
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Range {
    address: u64,
    size: u64,
}
impl Range {
    // Compact uniform records encode a 40-bit address in 256-byte units.
    fn packs(self) -> bool {
        self.address & 255 == 0 && self.address >> 48 == 0 && self.size < 1 << 18
    }
}

const STAGES: i32 = 7;
const SEPARATE: i32 = 128;
const TEXTURES: i32 = SEPARATE + 128;

#[inline]
fn fit(stage: i32, first: i32, n: i32, limit: i32) -> i32 {
    // Do not add first and n. Either guest value can be INT_MAX.
    if !(0..STAGES).contains(&stage) || !(0..limit).contains(&first) || n < 0 {
        0
    } else {
        n.min(limit - first)
    }
}

fn report(counter: &AtomicU32, limit: u32) -> bool {
    counter.load(Relaxed) < limit && counter.fetch_add(1, Relaxed) < limit
}

#[derive(Clone, Copy)]
struct Slots {
    stage: u32,
    first: u32,
    count: usize,
}
impl Slots {
    #[inline]
    fn bound(label: &CStr, stage: i32, first: i32, n: i32, limit: i32) -> Option<Self> {
        // Task/mesh share hull/domain slots. Ray tracing follows compute in
        // the resource table. Normalize once at the public binding boundary.
        let stage = match stage {
            6 => 3,
            7 => 4,
            8 => 6,
            s => s,
        };
        let count = fit(stage, first, n, limit);
        static WARNINGS: AtomicU32 = AtomicU32::new(0);
        if count != n && report(&WARNINGS, 16) {
            unsafe {
                dm_log(
                    c"[dm] [RED] %s stage %d first=%d n=%d: the host keeps %d slots a stage (%d resource stages), %d bound".as_ptr(),
                    label.as_ptr(), stage, first, n, limit, STAGES, count,
                );
            }
        }
        (count != 0).then_some(Self {
            stage: stage as u32,
            first: first as u32,
            count: count as usize,
        })
    }

    #[inline]
    fn args(self, op: Op) -> u32 {
        op as u32 | self.stage << 6 | self.first << 9 | (self.count as u32) << 17
    }
}

// Vertex, uniform and storage buffers share a packed 12-byte range.
#[inline]
unsafe fn packed_ranges(c: Cmd, op: Op, args: u32, ranges: *const Range, n: usize) -> bool {
    unsafe {
        if (0..n).any(|i| ranges.add(i).read_unaligned().size > u32::MAX as u64) {
            return false;
        }
        let p = reserve(c, op, args, n * 12);
        for i in 0..n {
            let r = ranges.add(i).read_unaligned();
            put(p, i * 12, r.address);
            put(p, i * 12 + 8, r.size as u32);
        }
    }
    true
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferBindVertexBuffers(
    c: Cmd,
    first: i32,
    n: i32,
    ranges: *const Range,
) {
    if first >= 16 && n == 1 {
        // Ignore a clear of a nonexistent stream.
        let r = unsafe { ranges.read_unaligned() };
        if r.address == 0 && r.size == 0 {
            return;
        }
    }
    if fit(0, first, n, 16) != n {
        static WARNINGS: AtomicU32 = AtomicU32::new(0);
        if report(&WARNINGS, 8) {
            unsafe {
                dm_log(
                    c"[dm] [RED] BindVertexBuffers first=%d n=%d".as_ptr(),
                    first,
                    n,
                )
            };
        }
        return;
    }
    unsafe {
        if n == 1 && ranges.read_unaligned().size <= u32::MAX as u64 {
            // Select the layout before allocating, then fetch the live
            // values after any guest command memory callback.
            let p = reserve(c, Op::VertexOne, 0, 16);
            let r = ranges.read_unaligned();
            put(p, 0, [first as u32, r.size as u32]);
            put(p, 8, r.address);
            return;
        }
        let args = first as u32 | (n as u32) << 8;
        if first >= 0 && compact() && packed_ranges(c, Op::CompactVertex, args, ranges, n as usize)
        {
            return;
        }
        let bytes = size_of::<Range>() * n as usize;
        let p = reserve(c, Op::Vertex, 0, 8 + bytes);
        put(p, 0, [first, n]);
        copy(p.add(8), ranges.cast(), bytes);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferBindVertexBuffer(
    c: Cmd,
    slot: i32,
    address: u64,
    size: usize,
) {
    let r = Range {
        address,
        size: size as u64,
    };
    unsafe { h_nvnCommandBufferBindVertexBuffers(c, slot, 1, &r) };
}

#[inline]
unsafe fn packed_uniform(c: Cmd, slots: Slots, ranges: *const Range) {
    let args = slots.stage | slots.first << 3 | (slots.count as u32) << 7;
    unsafe {
        let p = reserve(c, Op::CompactUniform, args, slots.count * 8);
        for i in 0..slots.count {
            let r = ranges.add(i).read_unaligned();
            put(p, i * 8, r.address >> 8 | r.size << 40);
        }
    }
}

#[inline]
unsafe fn buffers(c: Cmd, slots: Slots, ranges: *const Range, uniform: bool) {
    let pack = compact();
    unsafe {
        if pack && (!uniform || slots.count >= 2) {
            if uniform && (0..slots.count).all(|i| ranges.add(i).read_unaligned().packs()) {
                packed_uniform(c, slots, ranges);
                return;
            }
            let op = if uniform {
                Op::UniformSmall
            } else {
                Op::Storage
            };
            if packed_ranges(c, Op::CompactBuffers, slots.args(op), ranges, slots.count) {
                return;
            }
        }
        // A mixed-width array can still have packable individual uniforms.
        // Storage ranges fall back as a group to the full 64-bit layout.
        for i in 0..slots.count {
            let index = slots.first + i as u32;
            if !uniform {
                // Storage arrays are consumed after allocation. Uniforms
                // pass each range by value before reserving the record.
                let p = reserve(c, Op::Storage, 0, 24);
                put(p, 0, [slots.stage, index]);
                put(p, 8, ranges.add(i).read_unaligned());
                continue;
            }
            let r = ranges.add(i).read_unaligned();
            if pack && r.packs() {
                packed_uniform(
                    c,
                    Slots {
                        stage: slots.stage,
                        first: index,
                        count: 1,
                    },
                    &r,
                );
            } else if r.size <= u32::MAX as u64 {
                let p = reserve(c, Op::UniformSmall, 0, 16);
                put(p, 0, [slots.stage as u16, index as u16]);
                put(p, 4, r.size as u32);
                put(p, 8, r.address);
            } else {
                let p = reserve(c, Op::Uniform, 0, 24);
                put(p, 0, [slots.stage, index]);
                put(p, 8, r);
            }
        }
    }
}

macro_rules! buffer_bindings {
    ($single:ident, $many:ident, $one_label:expr, $many_label:expr, $uniform:literal) => {
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $single(c: Cmd, stage: i32, slot: i32, address: u64, size: usize) {
            if let Some(slots) = Slots::bound($one_label, stage, slot, 1, 16) {
                let r = Range {
                    address,
                    size: size as u64,
                };
                unsafe { buffers(c, slots, &r, $uniform) };
            }
        }
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $many(c: Cmd, stage: i32, first: i32, n: i32, ranges: *const Range) {
            if let Some(slots) = Slots::bound($many_label, stage, first, n, 16) {
                unsafe { buffers(c, slots, ranges, $uniform) };
            }
        }
    };
}

buffer_bindings!(
    h_nvnCommandBufferBindUniformBuffer,
    h_nvnCommandBufferBindUniformBuffers,
    c"BindUniformBuffer",
    c"BindUniformBuffers",
    true
);
buffer_bindings!(
    h_nvnCommandBufferBindStorageBuffer,
    h_nvnCommandBufferBindStorageBuffers,
    c"BindStorageBuffer",
    c"BindStorageBuffers",
    false
);

#[derive(Clone, Copy)]
enum Binding {
    Texture,
    Deferred,
    Separate,
    Sampler,
    Image,
}

// Handles are pool-relative indices. The GPU consumes the low 32 bits.
// Deferred arrays keep the caller's address so replay can refresh each chunk.
#[inline]
unsafe fn handles(c: Cmd, binding: Binding, stage: i32, first: i32, n: i32, data: *const u64) {
    if n < 0 {
        unsafe { dm_log(c"[dm] [RED] bind handle count %d".as_ptr(), n) };
        return;
    }
    let (op, label, limit) = match binding {
        Binding::Sampler => (Op::Sampler, c"BindSamplers", 128),
        Binding::Image => (Op::Image, c"BindImages", 32),
        _ => (Op::Texture, c"BindTextures", TEXTURES),
    };
    let first = if matches!(binding, Binding::Separate) {
        first.wrapping_add(SEPARATE)
    } else {
        first
    };
    let Some(slots) = Slots::bound(label, stage, first, n, limit) else {
        return;
    };
    if data.is_null() {
        return;
    }
    let defer = matches!(binding, Binding::Deferred);
    let pack = !defer && compact();
    for start in (0..slots.count).step_by(32) {
        let chunk = Slots {
            stage: slots.stage,
            first: slots.first + start as u32,
            count: (slots.count - start).min(32),
        };
        unsafe {
            let src = data.add(start);
            if pack {
                let p = reserve(c, Op::CompactHandles, chunk.args(op), chunk.count * 4);
                for i in 0..chunk.count {
                    put(p, i * 4, src.add(i).read_unaligned() as u32);
                }
            } else {
                let p = reserve(c, op, 0, 24 + chunk.count * 8);
                put(
                    p,
                    0,
                    [
                        chunk.stage,
                        chunk.first,
                        chunk.count as u32,
                        u32::from(defer),
                    ],
                );
                put(p, 16, if defer { src as u64 } else { 0 });
                for i in 0..chunk.count {
                    put(p, 24 + i * 8, src.add(i).read_unaligned() & 0xffff_ffff);
                }
            }
        }
    }
}

macro_rules! handle_array {
    ($name:ident, $binding:ident) => {
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $name(c: Cmd, stage: i32, first: i32, n: i32, data: *const u64) {
            unsafe { handles(c, Binding::$binding, stage, first, n, data) };
        }
    };
}
handle_array!(h_nvnCommandBufferBindTextures, Texture);
handle_array!(h_nvnCommandBufferBindTexturesDeferred, Deferred);
handle_array!(h_nvnCommandBufferBindSeparateTextures, Separate);
handle_array!(h_nvnCommandBufferBindSeparateSamplers, Sampler);
handle_array!(h_nvnCommandBufferBindImages, Image);

#[repr(C)]
struct SeparateHandle {
    value: u64,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferBindSeparateTexture(
    c: Cmd,
    stage: i32,
    slot: i32,
    h: SeparateHandle,
) {
    unsafe { handles(c, Binding::Separate, stage, slot, 1, &h.value) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferBindSeparateSampler(
    c: Cmd,
    stage: i32,
    slot: i32,
    h: SeparateHandle,
) {
    unsafe { handles(c, Binding::Sampler, stage, slot, 1, &h.value) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferBindImage(c: Cmd, stage: i32, slot: i32, handle: u64) {
    unsafe { handles(c, Binding::Image, stage, slot, 1, &handle) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferBindTexture(c: Cmd, stage: i32, slot: i32, handle: u64) {
    // Single combined bindings are patched in place by some callers. Keep
    // the entire handle exactly 16 bytes from the start of the record.
    if let Some(slots) = Slots::bound(c"BindTexture", stage, slot, 1, TEXTURES) {
        unsafe {
            let p = reserve(c, Op::TextureOne, 0, 16);
            put(p, 0, [slots.stage, slots.first]);
            put(p, 8, handle);
        }
    }
}

// The graphics and compute groups each expose eight banks in c[24].
// dmsh_abi.h defines their byte spacing and count.
unsafe fn push(c: Cmd, compute: bool, block: u64, offset: u64, n: u64, data: *const u8) {
    const BLOCKS: u64 = 8;
    const SIZE: u64 = 256;
    if block >= BLOCKS {
        static WARNINGS: AtomicU32 = AtomicU32::new(0);
        if report(&WARNINGS, 1) {
            let group = if compute { c"compute" } else { c"graphics" };
            unsafe {
                dm_log(
                    c"[dm] [RED] %s push constants into block %llu (%#llx + %#llx): the host keeps %llu, dropped".as_ptr(),
                    group.as_ptr(), block, offset, n, BLOCKS,
                );
            }
        }
        return;
    }
    if offset > SIZE || n > SIZE - offset || data.is_null() {
        static WARNINGS: AtomicU32 = AtomicU32::new(0);
        if report(&WARNINGS, 8) {
            unsafe {
                dm_log(
                    c"[dm] [RED] push constants at %#llx + %#llx: beyond the host's %#x-byte block, dropped".as_ptr(),
                    offset, n, SIZE as u32,
                );
            }
        }
        return;
    }
    unsafe {
        let p = reserve(c, Op::Push, 0, 8 + n as usize);
        put(p, 0, [u16::from(compute), (block * SIZE + offset) as u16]);
        put(p, 4, n as u32);
        copy(p.add(8), data, n as usize);
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferPushGraphicsConstants(
    c: Cmd,
    block: u64,
    off: u64,
    n: u64,
    data: *const u8,
) {
    unsafe { push(c, false, block, off, n, data) };
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferPushComputeConstants(
    c: Cmd,
    block: u64,
    off: u64,
    n: u64,
    data: *const u8,
) {
    unsafe { push(c, true, block, off, n, data) };
}

// These front-end hints have no corresponding Metal command. Preserve the
// first diagnostic for each, including non-default interpolation and clamp.
macro_rules! once {
    ($message:expr, $($value:expr),+) => {{
        static SEEN: AtomicBool = AtomicBool::new(false);
        if !SEEN.load(Relaxed) && !SEEN.swap(true, Relaxed) {
            unsafe { dm_log($message.as_ptr(), $($value),+) };
        }
    }};
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferSetProvokingVertexMode(_: Cmd, mode: i32) {
    if mode != 0 {
        once!(c"[dm] [RED] nvnCommandBufferSetProvokingVertexMode %d (the last vertex): Metal's flat values come from the first vertex", mode);
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferSetFloatBlendClamp(_: Cmd, max: u32) {
    if max != 0 {
        once!(c"[dm] [RED] nvnCommandBufferSetFloatBlendClamp %u (a float blend result that overflows becomes the largest finite value): Metal stores infinity", max);
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferSetRecordingMode(_: Cmd, mode: i32) {
    once!(c"[dm] [nvn] nvnCommandBufferSetRecordingMode %d: the host records every command buffer alike", mode);
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferSetGeometryProcessingMode(_: Cmd, mode: i32) {
    once!(
        c"[dm] [nvn] nvnCommandBufferSetGeometryProcessingMode %d: no effect on Metal",
        mode
    );
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferSetComputeWorkloadPriority(_: Cmd, a: i32, b: i32) {
    once!(c"[dm] [nvn] nvnCommandBufferSetComputeWorkloadPriority %d %d: Metal runs compute in submission order, with no priority", a, b);
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferSetComputeOverlapMode(_: Cmd, mode: i32) {
    once!(c"[dm] [nvn] nvnCommandBufferSetComputeOverlapMode %d: the host runs compute in submission order", mode);
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_nvnCommandBufferSetRepresentativeFragmentTest(_: Cmd, enable: i32) {
    once!(c"[dm] [nvn] nvnCommandBufferSetRepresentativeFragmentTest %d: Metal runs every fragment, which either setting allows", enable);
}
