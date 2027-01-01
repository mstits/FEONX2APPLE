// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! NVN render and compute commands. Replay owns the current block until it
//! hands it to the encode thread. Metal objects in its first nobj payload
//! words have a +1 until that thread consumes them. A non-recording encoder
//! instead receives the same command directly, borrowing the arguments.
use core::ffi::{CStr, c_char, c_void};
use core::ptr;
use core::sync::atomic::{AtomicPtr, Ordering::Relaxed};

type Id = *mut c_void;
type Text = *const c_char;

#[link(name = "objc")]
unsafe extern "C" {
    fn objc_retain(object: Id) -> Id;
    fn sel_registerName(name: Text) -> Id;
    fn objc_msgSend();
}

// Each selector has one address for the life of the process. Even when
// recording is off, keep selector registration out of the draw loop.
macro_rules! send {
    ($receiver:expr, $selector:literal $(, $ty:ty => $arg:expr)* ; $result:ty) => {{
        static SELECTOR: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
        let mut sel = SELECTOR.load(Relaxed);
        if sel.is_null() {
            sel = sel_registerName($selector.as_ptr());
            SELECTOR.store(sel, Relaxed);
        }
        let invoke: unsafe extern "C" fn(Id, Id $(, $ty)*) -> $result =
            core::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        invoke($receiver, sel $(, $arg)*)
    }};
}

const WORDS: usize = 8192;
#[repr(C)]
struct Block {
    next: *mut Block,
    len: u32,
    words: [u64; WORDS],
}

#[repr(C)]
struct Stream {
    singleton: *const Id,
    current: *mut *mut Block,
    slow: unsafe extern "C" fn(u32, u32, u32) -> *mut u64,
    draws: *mut u64,
    dispatches: *mut u32,
    address_note: unsafe extern "C" fn(Text, isize, u64, i32),
}
unsafe extern "C" {
    static feo_m1_stream: Stream;
}

const _: () = {
    assert!(core::mem::offset_of!(Block, words) == 16);
    assert!(size_of::<Stream>() == 48);
};

#[inline(always)]
unsafe fn recording(encoder: Id) -> bool {
    unsafe { !encoder.is_null() && encoder == *feo_m1_stream.singleton }
}

// Never take a reference to a new block: its unused words are uninitialized.
// Only the slow path publishes a full block, which may immediately be reused.
#[inline(always)]
unsafe fn emit<const N: usize>(op: u32, objects: u32, payload: [u64; N]) {
    unsafe {
        let block = *feo_m1_stream.current;
        let dst = if !block.is_null() && (*block).len as usize + N < WORDS {
            let len = (*block).len;
            let p = (&raw mut (*block).words).cast::<u64>().add(len as usize);
            (*block).len = len + 1 + N as u32;
            p.write(op as u64 | ((objects as u64) << 16) | ((N as u64) << 32));
            p.add(1)
        } else {
            (feo_m1_stream.slow)(op, objects, N as u32)
        };
        dst.cast::<[u64; N]>().write(payload);
    }
}

#[inline(always)]
unsafe fn check_address(gpu: u64, description: &CStr, slot: isize) {
    if gpu < 0x10_0000 {
        unsafe { (feo_m1_stream.address_note)(description.as_ptr(), slot, gpu, 0) };
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Viewport([f64; 6]);
#[repr(C)]
#[derive(Clone, Copy)]
struct Scissor([u64; 4]);
#[repr(C)]
#[derive(Clone, Copy)]
struct Size([u64; 3]);

// Keep the command's stream representation and direct Metal signature
// adjacent. In particular, float payloads occupy a full word apiece.
macro_rules! command {
    ($name:ident($($arg:ident: $ty:ty),*), $op:literal, $owners:literal, $payload:expr,
     $selector:literal $(, $method_ty:ty => $value:expr)* $(; $before:block)?) => {
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $name(encoder: Id, $($arg: $ty),*) {
            unsafe {
                $($before)?
                if recording(encoder) {
                    emit($op, $owners, $payload);
                } else {
                    send!(encoder, $selector $(, $method_ty => $value)*; ());
                }
            }
        }
    };
}

command!(enc_r_pso(p: Id), 15, 1, [objc_retain(p) as u64], c"setRenderPipelineState:", Id => p);
command!(enc_r_dss(s: Id), 16, 1, [objc_retain(s) as u64], c"setDepthStencilState:", Id => s);
command!(enc_r_viewport(v: Viewport), 17, 0, v.0.map(f64::to_bits), c"setViewport:", Viewport => v);
command!(enc_r_scissor(r: Scissor), 18, 0, r.0, c"setScissorRect:", Scissor => r);
command!(enc_r_cull(mode: u64), 19, 0, [mode], c"setCullMode:", u64 => mode);
command!(enc_r_winding(w: u64), 20, 0, [w], c"setFrontFacingWinding:", u64 => w);
command!(enc_r_fill(mode: u64), 21, 0, [mode], c"setTriangleFillMode:", u64 => mode);
command!(enc_r_depth_bias(units: f32, slope: f32, clamp: f32), 22, 0,
    [units, slope, clamp].map(|x| x.to_bits() as u64),
    c"setDepthBias:slopeScale:clamp:", f32 => units, f32 => slope, f32 => clamp);
command!(enc_r_depth_clip(clip: bool), 23, 0, [u64::from(!clip)],
    c"setDepthClipMode:", u64 => u64::from(!clip));
command!(enc_r_depth_bounds(lo: f32, hi: f32), 24, 0, [lo, hi].map(|x| x.to_bits() as u64),
    c"setDepthTestMinBound:maxBound:", f32 => lo, f32 => hi);
command!(enc_r_stencil_ref(front: u32, back: u32), 25, 0, [front as u64, back as u64],
    c"setStencilFrontReferenceValue:backReferenceValue:", u32 => front, u32 => back);
command!(enc_r_blend_color(r: f32, g: f32, b: f32, a: f32), 26, 0,
    [r, g, b, a].map(|x| x.to_bits() as u64),
    c"setBlendColorRed:green:blue:alpha:", f32 => r, f32 => g, f32 => b, f32 => a);
command!(enc_r_visibility(mode: u64, offset: u64), 27, 0, [mode, offset],
    c"setVisibilityResultMode:offset:", u64 => mode, u64 => offset);

#[inline(always)]
unsafe fn draw() {
    unsafe { *feo_m1_stream.draws = (*feo_m1_stream.draws).wrapping_add(1) };
}
#[inline(always)]
unsafe fn dispatch() {
    unsafe { *feo_m1_stream.dispatches = (*feo_m1_stream.dispatches).wrapping_add(1) };
}

command!(enc_r_draw(p: u64, first: u64, count: u64), 30, 0, [p, first, count],
    c"drawPrimitives:vertexStart:vertexCount:", u64 => p, u64 => first, u64 => count;
    { draw(); });
command!(enc_r_draw_instanced(p: u64, first: u64, count: u64, instances: u64, base: u64),
    31, 0, [p, first, count, instances, base],
    c"drawPrimitives:vertexStart:vertexCount:instanceCount:baseInstance:",
    u64 => p, u64 => first, u64 => count, u64 => instances, u64 => base;
    { draw(); });
command!(enc_r_draw_indirect(p: u64, address: u64), 32, 0, [p, address],
    c"drawPrimitives:indirectBuffer:", u64 => p, u64 => address;
    { check_address(address, c"indirect draw record", -1); draw(); });
command!(enc_r_draw_indexed(p: u64, n: u64, kind: u64, address: u64, len: u64, instances: u64, vertex: i64, base: u64),
    33, 0, [p, n, kind, address, len, instances, vertex as u64, base],
    c"drawIndexedPrimitives:indexCount:indexType:indexBuffer:indexBufferLength:instanceCount:baseVertex:baseInstance:",
    u64 => p, u64 => n, u64 => kind, u64 => address, u64 => len, u64 => instances, i64 => vertex, u64 => base;
    { check_address(address, c"index buffer", -1); draw(); });
command!(enc_r_draw_indexed_indirect(p: u64, kind: u64, address: u64, len: u64, indirect: u64),
34, 0, [p, kind, address, len, indirect],
c"drawIndexedPrimitives:indexType:indexBuffer:indexBufferLength:indirectBuffer:",
u64 => p, u64 => kind, u64 => address, u64 => len, u64 => indirect;
{
    check_address(address, c"index buffer", -1);
    check_address(indirect, c"indexed indirect draw record", -1);
    draw();
});
command!(enc_r_exec_icb(buffer: Id, range: u64), 35, 1, [objc_retain(buffer) as u64, range],
    c"executeCommandsInBuffer:indirectBuffer:", Id => buffer, u64 => range;
    { check_address(range, c"indirect command buffer range", -1); draw(); });
command!(enc_c_pso(p: Id), 42, 1, [objc_retain(p) as u64], c"setComputePipelineState:", Id => p);
command!(enc_c_dispatch(n: Size, threads: Size), 43, 0,
    [n.0[0], n.0[1], n.0[2], threads.0[0], threads.0[1], threads.0[2]],
    c"dispatchThreadgroups:threadsPerThreadgroup:", Size => n, Size => threads;
    { dispatch(); });
command!(enc_c_dispatch_indirect(indirect: u64, threads: Size), 44, 0,
    [indirect, threads.0[0], threads.0[1], threads.0[2]],
    c"dispatchThreadgroupsWithIndirectBuffer:threadsPerThreadgroup:", u64 => indirect, Size => threads;
    { dispatch(); check_address(indirect, c"indirect dispatch record", -1); });

// Counter heaps are still ARC-owned by the queue. A submitted slot stays
// busy until the completion callback has copied out *all* of its timestamps.
// The submit thread never waits for a slot or starts a partial periodic frame.
use core::sync::atomic::{
    AtomicI32, AtomicU64,
    Ordering::{Acquire, Release, SeqCst},
};
use std::sync::Mutex;

const COUNTERS: usize = 4096;
const CHUNK: usize = COUNTERS / 2;
const HEAPS: usize = 8;
const SLOTS: usize = 4;
const LIMIT: usize = CHUNK * HEAPS;
const RENDER: u8 = b'R';

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Label {
    kind: u8,
    w: u16,
    h: u16,
    colors: u8,
    depth: u8,
    loads: u8,
    draws: u32,
    segment: u32,
    pass: u64,
    load_kb: u32,
    store_kb: u32,
    color_format: u16,
    depth_format: u16,
    start: u64,
    end: u64,
}

#[repr(C)]
struct Slot {
    heaps: [Id; HEAPS],
    used: i32,
    busy: AtomicI32,
}

#[repr(C)]
struct Profile {
    slots: *mut Slot,
    slot: *mut i32,
    last: *mut i32,
    labels: *mut *mut Label,
    capacity: *mut i32,
    count: *mut i32,
    dropped: *mut i32,
    state: *mut i32,
    index: *mut i32,
    first: *mut i64,
    through: *mut i64,
    every: *mut i64,
    frame: *mut u64,
    skipped: *mut u64,
    encoder: *mut Id,
    minimum_ms: *mut f64,
    quiet: *mut u64,
    reported: *mut u64,
    load: *const u64,
    store: *const u64,
    last_load: *const u64,
    last_store: *const u64,
    pass: *const u64,
    draws: *const u64,
    current: *const AtomicU64,
    segment: *const u32,
    copies: *const u32,
    dispatches: *const u32,
    updates: *const u32,
    segment_work: *mut i32,
    pending: *mut i32,
    heap: *const Id,
    device: *const Id,
    now: unsafe extern "C" fn() -> u64,
    finish: unsafe extern "C" fn(),
}

const _: () = {
    assert!(size_of::<Profile>() == 280);
    assert!(size_of::<Slot>() == 72);
    assert!(size_of::<Label>() == 64);
    assert!(core::mem::offset_of!(Label, start) == 48);
};

unsafe extern "C" {
    static feo_m1_profile: Profile;
    fn dm_log(fmt: Text, ...);
    fn mtl_gpu_ms(frame: u64) -> f64;
    fn getenv(name: Text) -> *mut c_char;
    fn atol(s: Text) -> i64;
    fn atof(s: Text) -> f64;
    fn realloc(p: Id, bytes: usize) -> Id;
    fn free(p: Id);
    fn objc_getClass(name: Text) -> Id;
    fn objc_release(object: Id);
    fn objc_storeStrong(slot: *mut Id, object: Id);
}

fn enabled(first: i64, through: i64, every: i64, frame: i64) -> bool {
    if every > 0 {
        frame > 0 && frame % every == 0
    } else {
        frame >= first && frame <= through
    }
}

#[cold]
unsafe fn configure(p: &Profile) {
    unsafe {
        let value = getenv(c"DM_NVN_GPUPROF".as_ptr());
        if value.is_null() {
            *p.first = -1;
            *p.through = -1;
            return;
        }
        let bytes = CStr::from_ptr(value).to_bytes();
        if bytes.starts_with(b"every:") {
            *p.every = atol(value.add(6));
            *p.first = if *p.every > 0 { 0 } else { -1 };
            if *p.every > 0 {
                dm_log(
                    c"[dm] [nvn-mtl] DM_NVN_GPUPROF: one frame in every %ld profiled".as_ptr(),
                    *p.every,
                );
            }
        } else {
            *p.first = atol(value);
            *p.through = bytes
                .iter()
                .position(|&b| b == b'-')
                .map_or(*p.first, |i| atol(value.add(i + 1)));
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn gp_active() -> i32 {
    unsafe {
        let p = &feo_m1_profile;
        if *p.first == -1 {
            return 0;
        }
        if *p.first == -2 {
            configure(p);
            if *p.first < 0 {
                return 0;
            }
        }
        i32::from(enabled(
            *p.first,
            *p.through,
            *p.every,
            (*p.current).load(SeqCst) as i64,
        ))
    }
}

#[repr(C)]
struct Range {
    start: usize,
    length: usize,
}

unsafe fn timestamp(encoder: Id, render: bool, end: bool, heap: Id, index: usize) {
    unsafe {
        if render {
            send!(encoder, c"writeTimestampWithGranularity:afterStage:intoHeap:atIndex:",
                i64 => 0, u64 => if end { 2 } else { 1 }, Id => heap, usize => index; ());
        } else {
            send!(encoder, c"writeTimestampWithGranularity:intoHeap:atIndex:",
                i64 => 0, Id => heap, usize => index; ());
        }
    }
}

fn select_slot(last: i32, mut busy: impl FnMut(usize) -> bool) -> Option<usize> {
    (0..SLOTS)
        .map(|offset| ((last + 1) as usize + offset) % SLOTS)
        .find(|&i| !busy(i))
}

unsafe fn start_profile(p: &Profile, frame: u64) -> bool {
    unsafe {
        if *p.every > 0 && *p.skipped == frame {
            return false;
        }
        let Some(slot) = select_slot(*p.last, |i| (*p.slots.add(i)).busy.load(Acquire) != 0) else {
            if *p.every > 0 {
                *p.skipped = frame;
            }
            return false;
        };
        *p.slot = slot as i32;
        *p.last = slot as i32;
        (*p.slots.add(slot)).used = 0;
        *p.state = 1;
        *p.count = 0;
        *p.dropped = 0;
        *p.frame = frame;
        true
    }
}

// The first use of each heap in a frame invalidates the previous samples.
// On a later allocation failure keep the recorded prefix for diagnostics.
unsafe fn profile_heap(p: &Profile, hi: usize) -> Option<Id> {
    unsafe {
        let slot = p.slots.add(*p.slot as usize);
        let heap = &raw mut (*slot).heaps[hi];
        if hi >= (*slot).used as usize {
            if (*heap).is_null() {
                let desc = send!(objc_getClass(c"MTL4CounterHeapDescriptor".as_ptr()), c"new"; Id);
                send!(desc, c"setType:", i64 => 1; ());
                send!(desc, c"setCount:", usize => COUNTERS; ());
                let mut error = ptr::null_mut();
                let object = send!(*p.device, c"newCounterHeapWithDescriptor:error:",
                    Id => desc, *mut Id => &mut error; Id);
                objc_release(desc);
                if object.is_null() {
                    if hi == 0 {
                        let desc = send!(error, c"description"; Id);
                        dm_log(
                            c"[dm] [nvn-mtl] [RED] GPUPROF: no counter heap: %s".as_ptr(),
                            send!(desc, c"UTF8String"; Text),
                        );
                        *p.first = -1;
                        *p.state = 0;
                        *p.slot = -1;
                    } else {
                        *p.dropped += 1;
                    }
                    return None;
                }
                objc_storeStrong(heap, object);
                objc_release(object);
            }
            send!(*heap, c"invalidateCounterRange:", Range => Range{start:0, length:COUNTERS}; ());
            (*slot).used = (hi + 1) as i32;
        }
        Some(*heap)
    }
}

unsafe fn color_attachment(pass: Id, i: usize) -> Id {
    unsafe {
        let colors = send!(pass, c"colorAttachments"; Id);
        send!(colors, c"objectAtIndexedSubscript:", usize => i; Id)
    }
}

impl Label {
    unsafe fn dimensions(&mut self, attachment: Id, texture: Id) {
        unsafe {
            let level = send!(attachment, c"level"; usize) as u32;
            self.w = send!(texture, c"width"; usize).wrapping_shr(level).max(1) as u16;
            self.h = send!(texture, c"height"; usize).wrapping_shr(level).max(1) as u16;
            self.loads += u8::from(send!(attachment, c"loadAction"; usize) == 1);
        }
    }

    unsafe fn attachments(&mut self, pass: Id) {
        unsafe {
            for i in 0..8 {
                let c = color_attachment(pass, i);
                let t = send!(c, c"texture"; Id);
                if t.is_null() {
                    continue;
                }
                if self.colors == 0 {
                    self.color_format = send!(t, c"pixelFormat"; usize) as u16;
                }
                self.colors += 1;
                self.dimensions(c, t);
            }
            let depth = send!(pass, c"depthAttachment"; Id);
            let mut t = send!(depth, c"texture"; Id);
            if t.is_null() {
                let stencil = send!(pass, c"stencilAttachment"; Id);
                t = send!(stencil, c"texture"; Id);
            } else {
                self.depth = 1;
                self.dimensions(depth, t);
            }
            self.depth_format = send!(t, c"pixelFormat"; usize) as u16;
            let w = send!(pass, c"renderTargetWidth"; usize);
            let h = send!(pass, c"renderTargetHeight"; usize);
            if w != 0 {
                self.w = w as u16;
            }
            if h != 0 {
                self.h = h as u16;
            }
        }
    }

    unsafe fn begin(p: &Profile, kind: u8, descriptor: Id) -> Self {
        unsafe {
            let mut label = Self {
                kind,
                segment: *p.segment,
                pass: *p.pass,
                start: (p.now)(),
                ..Self::default()
            };
            if kind == RENDER {
                label.draws = *p.draws as u32;
            } else {
                label.draws = *p.copies;
                label.w = *p.dispatches as u16;
                label.h = *p.updates as u16;
            }
            if !descriptor.is_null() {
                label.attachments(descriptor);
            }
            label
        }
    }

    unsafe fn finish(&mut self, p: &Profile) {
        unsafe {
            self.end = (p.now)();
            if self.kind == RENDER {
                self.load_kb = ((*p.load).wrapping_sub(*p.last_load) >> 10) as u32;
                self.store_kb = ((*p.store).wrapping_sub(*p.last_store) >> 10) as u32;
                self.draws = (*p.draws as u32).wrapping_sub(self.draws);
            } else {
                self.draws = (*p.copies).wrapping_sub(self.draws);
                self.w = (*p.dispatches as u16).wrapping_sub(self.w);
                self.h = (*p.updates as u16).wrapping_sub(self.h);
            }
        }
    }
}

// Profiled frames tend to have similar encoder counts. Start close to the
// last sample instead of allocating a full counter heap for a short frame.
// This is only a size hint. An outstanding report owns its allocation.
const MIN_LABELS: usize = 64;
static LABEL_HINT: core::sync::atomic::AtomicUsize =
    core::sync::atomic::AtomicUsize::new(MIN_LABELS);

fn label_hint(count: usize) -> usize {
    count.clamp(MIN_LABELS, LIMIT).next_power_of_two()
}

unsafe fn grow_labels(p: &Profile) -> bool {
    unsafe {
        let capacity = *p.capacity as usize;
        let mut new = if capacity == 0 {
            LABEL_HINT.load(Relaxed)
        } else {
            (2 * capacity).clamp(CHUNK, LIMIT)
        };
        let mut next = realloc((*p.labels).cast(), new * size_of::<Label>());
        if next.is_null() && capacity == 0 && new > MIN_LABELS {
            new = MIN_LABELS;
            next = realloc(ptr::null_mut(), new * size_of::<Label>());
        }
        if next.is_null() {
            return false;
        }
        *p.labels = next.cast();
        *p.capacity = new as i32;
        true
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn gp_begin(encoder: Id, kind: u8, pass: Id) {
    unsafe {
        let p = &feo_m1_profile;
        *p.segment_work = 1;
        if *p.pending >= 0 {
            let boundary = *p.pending as usize;
            *p.pending = -1;
            timestamp(encoder, kind == RENDER, false, *p.heap, boundary);
        }
        if *p.every != 0 {
            (p.finish)();
        }
        if gp_active() == 0 || *p.state == 2 {
            return;
        }
        if *p.state == 0 && !start_profile(p, (*p.current).load(SeqCst)) {
            return;
        }
        if *p.slot < 0 {
            return;
        }
        let index = *p.count as usize;
        if *p.dropped != 0 || index >= LIMIT {
            *p.dropped = (*p.dropped).wrapping_add(1);
            return;
        }
        let Some(heap) = profile_heap(p, index / CHUNK) else {
            return;
        };
        if index >= *p.capacity as usize && !grow_labels(p) {
            *p.dropped += 1;
            return;
        }
        (*p.labels).add(index).write(Label::begin(p, kind, pass));
        *p.index = index as i32;
        *p.encoder = encoder;
        timestamp(encoder, kind == RENDER, false, heap, 2 * (index % CHUNK));
        *p.count += 1;
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn gp_end(encoder: Id) {
    unsafe {
        let p = &feo_m1_profile;
        if *p.index < 0 || *p.encoder != encoder || *p.slot < 0 {
            return;
        }
        let index = *p.index as usize;
        *p.index = -1;
        *p.encoder = ptr::null_mut();
        let label = &mut *(*p.labels).add(index);
        label.finish(p);
        let heap = (*p.slots.add(*p.slot as usize)).heaps[index / CHUNK];
        timestamp(
            encoder,
            label.kind == RENDER,
            true,
            heap,
            2 * (index % CHUNK) + 1,
        );
    }
}

// The completed frame can be reported from either queue. Serialize logging
// and the quiet-frame countdown, but release the slot before formatting.
static REPORT: Mutex<()> = Mutex::new(());

unsafe fn resolve(slot: *const Slot, heaps: usize, n: usize) -> Option<Vec<[u64; 2]>> {
    let mut times = Vec::new();
    times.try_reserve_exact(n).ok()?;
    times.resize(n, [0u64; 2]);
    for (i, chunk) in times.chunks_mut(CHUNK).take(heaps).enumerate() {
        unsafe {
            let data = send!((*slot).heaps[i], c"resolveCounterRange:",
                Range => Range {start: 0, length: chunk.len() * 2}; Id);
            let bytes = send!(data, c"bytes"; *const u8);
            let size = size_of_val(chunk);
            if bytes.is_null() || send!(data, c"length"; usize) < size {
                return None;
            }
            ptr::copy_nonoverlapping(bytes, chunk.as_mut_ptr().cast(), size);
        }
    }
    Some(times)
}

#[derive(Default)]
struct Sample {
    sum_ms: f64,
    span_ms: f64,
    missing: i32,
    base: u64,
}

fn sampled([a, b]: [u64; 2]) -> bool {
    a != 0 && b >= a
}

fn summarize(times: &[[u64; 2]], tick_ns: f64) -> Sample {
    let mut sample = Sample::default();
    let mut last = 0;
    for &[a, b] in times {
        if !sampled([a, b]) {
            sample.missing += 1;
            continue;
        }
        sample.sum_ms += (b - a) as f64 * tick_ns / 1e6;
        if sample.base == 0 || a < sample.base {
            sample.base = a;
        }
        last = last.max(b);
    }
    if last > sample.base {
        sample.span_ms = (last - sample.base) as f64 * tick_ns / 1e6;
    }
    if let Some(&[start, _]) = times.first()
        && start != 0
    {
        sample.base = start;
    }
    sample
}

fn quiet_frame(minimum: f64, trigger: f64, dropped: i32, quiet: &mut u64) -> bool {
    if minimum > 0.0 && trigger < minimum && dropped == 0 {
        let n = *quiet;
        *quiet = n.wrapping_add(1);
        return !n.is_multiple_of(600);
    }
    false
}

unsafe fn report_lines(
    times: &[[u64; 2]],
    labels: &[Label],
    frame: u64,
    dropped: i32,
    tick_ns: f64,
    sample: Sample,
) {
    let (mut loads, mut stores, mut passes) = (0u64, 0u64, 0i32);
    let (mut render, mut compute) = (0.0, 0.0);
    for (index, (&[a, b], l)) in times.iter().zip(labels).enumerate() {
        if !sampled([a, b]) {
            continue;
        }
        let us = (b - a) as f64 * tick_ns / 1e3;
        let relative = a.wrapping_sub(sample.base) as i64 as f64 * tick_ns / 1e3;
        let cpu_start = l.start.wrapping_sub(labels[0].start) as i64 as f64 / 1e3;
        let duration = if l.end == 0 {
            -1.0
        } else {
            l.end.wrapping_sub(l.start) as i64 as f64 / 1e3
        };
        if l.kind == RENDER {
            render += us;
            loads += l.load_kb as u64;
            stores += l.store_kb as u64;
            passes += 1;
            unsafe {
                dm_log(c"[dm] [nvn-mtl] [gpuprof] F%llu %4d %8.1f us render pass %llu %ux%u colors %u depth %u loads %u draws %u start %+.1f seg %u load %u KB store %u KB fmt %u/%u cpu start %+.1f duration %.1f us".as_ptr(),
                    frame, index as i32, us, l.pass, l.w as u32, l.h as u32, l.colors as u32, l.depth as u32, l.loads as u32,
                    l.draws, relative, l.segment, l.load_kb, l.store_kb, l.color_format as u32, l.depth_format as u32, cpu_start, duration);
            }
        } else {
            compute += us;
            unsafe {
                dm_log(c"[dm] [nvn-mtl] [gpuprof] F%llu %4d %8.1f us compute / copy after pass %llu start %+.1f seg %u copies %u (uniform updates %u) dispatches %u cpu start %+.1f duration %.1f us".as_ptr(),
                    frame, index as i32, us, l.pass, relative, l.segment, l.draws, l.h as u32, l.w as u32, cpu_start, duration);
            }
        }
    }
    let mut extra = String::new();
    if dropped != 0 {
        extra.push_str(&format!(", {dropped} encoders dropped"));
    }
    if sample.missing != 0 {
        extra.push_str(&format!(", {} without timestamps", sample.missing));
    }
    extra.push('\0');
    unsafe {
        dm_log(c"[dm] [nvn-mtl] [gpuprof] frame %llu: render %.2f ms, compute / copy %.2f ms over %d encoders (%d render passes, attachments load %.1f MB store %.1f MB), first start to last end %.2f ms%s".as_ptr(),
            frame, render / 1e3, compute / 1e3, times.len() as i32, passes, loads as f64 / 1024.0,
            stores as f64 / 1024.0, sample.span_ms, extra.as_ptr().cast::<c_char>());
    }
}

// The ARC block copies this small descriptor by value. It becomes the sole
// owner of the malloc-backed label array until gp_report frees it. Never
// let the next encoder reuse a buffer still in flight on a completion queue.
#[repr(C)]
struct FrameReport {
    slot: i32,
    heaps: i32,
    count: i32,
    dropped: i32,
    labels: *mut Label,
    frame: u64,
}
const _: () = {
    assert!(size_of::<FrameReport>() == 32);
    assert!(core::mem::offset_of!(FrameReport, labels) == 16);
};

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gp_finish(periodic: i32, out: *mut FrameReport) -> i32 {
    unsafe {
        let p = &feo_m1_profile;
        if *p.state != 1 || *p.slot < 0 || (*p.every != 0) != (periodic != 0) {
            return 0;
        }
        if periodic != 0 {
            if *p.frame == (*p.current).load(SeqCst) {
                return 0;
            }
        } else if gp_active() != 0 {
            return 0;
        }
        let slot = p.slots.add(*p.slot as usize);
        out.write(FrameReport {
            slot: *p.slot,
            heaps: (*slot).used,
            count: *p.count,
            dropped: *p.dropped,
            labels: p.labels.replace(ptr::null_mut()),
            frame: *p.frame,
        });
        LABEL_HINT.store(label_hint(*p.count as usize), Relaxed);
        *p.capacity = 0;
        *p.state = if periodic != 0 { 0 } else { 2 };
        *p.slot = -1;
        *p.count = 0;
        *p.dropped = 0;
        *p.index = -1;
        *p.encoder = ptr::null_mut();
        (*slot).busy.store(1, Release);
        1
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn gp_report(
    index: i32,
    heaps: i32,
    n: i32,
    dropped: i32,
    labels: *mut Label,
    frame: u64,
) {
    let _guard = REPORT.lock().unwrap_or_else(|e| e.into_inner());
    unsafe {
        let p = &feo_m1_profile;
        let slot = p.slots.add(index as usize);
        let times = if n != 0 && labels.is_null() {
            None
        } else {
            resolve(slot, heaps as usize, n as usize)
        };
        (*slot).busy.store(0, Release);
        if let Some(times) = times {
            let tick_ns = 1e9 / send!(*p.device, c"queryTimestampFrequency"; u64) as f64;
            let sample = summarize(&times, tick_ns);
            let gpu_ms = mtl_gpu_ms(frame);
            let mut trigger = if sample.sum_ms > sample.span_ms {
                sample.sum_ms
            } else {
                sample.span_ms
            };
            if gpu_ms > trigger {
                trigger = gpu_ms;
            }
            if *p.minimum_ms < 0.0 {
                let value = getenv(c"DM_NVN_GPUPROF_MIN".as_ptr());
                *p.minimum_ms = if value.is_null() { 0.0 } else { atof(value) };
                if *p.minimum_ms > 0.0 {
                    dm_log(c"[dm] [nvn-mtl] DM_NVN_GPUPROF_MIN: frames under %.1f ms (sum / span / GPU) are not reported (one in 600 is)".as_ptr(),
                        *p.minimum_ms);
                }
            }
            if !quiet_frame(*p.minimum_ms, trigger, dropped, &mut *p.quiet) {
                let rows = if n > 0 {
                    core::slice::from_raw_parts(labels, n as usize)
                } else {
                    &[]
                };
                report_lines(&times, rows, frame, dropped, tick_ns, sample);
                *p.reported = (*p.reported).wrapping_add(1);
            }
        }
        free(labels.cast());
    }
}

// A full consumer barrier makes all previous attachments safe. On a relaxed
// entry, an aliased heap needs a flush only when a different texture uses it.
// Buffer-backed and sparse stores conservatively dirty every heap. The root
// set is independent: a pre-fragment read also needs stage ordering.
const ATTACHMENTS: u32 = (1 << 18) - 1;
const ROOTS: usize = 64;
const OWNERS: usize = 32;
const ALIAS: u64 = 2;
const ALL_STAGES: u64 = i64::MAX as u64;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Tenant {
    owner: Id,
    texture: Id,
}

#[repr(C)]
struct Hazards {
    roots: *mut [Id; ROOTS],
    root_count: *mut i32,
    root_all: *mut i32,
    seen: *mut i32,
    owners: *mut [Tenant; OWNERS],
    owner_count: *mut i32,
    owner_all: *mut i32,
    wrote_buffer: *mut i32,
    primitive: *mut i32,
    game: *mut i32,
    last_relaxed: *mut i32,
    clear_relaxed: *mut i32,
    relaxed: *mut i32,
    flushed: *mut i32,
    mask: *mut u32,
    descriptor: *mut Id,
    skip: *mut u64,
    full: *mut u64,
    need: *mut u64,
    free: *mut u64,
    wrote: *mut u64,
    buffers: *mut u64,
    overflow: *mut u64,
    skipped: *mut u64,
    owner: unsafe extern "C" fn(Id, *mut Id) -> Id,
    sync: unsafe extern "C" fn(),
    dump: unsafe extern "C" fn(Id, i32, i32),
    visibility: unsafe extern "C" fn() -> u64,
    scoped: unsafe extern "C" fn() -> i32,
    defer: unsafe extern "C" fn() -> i32,
    game_mode: unsafe extern "C" fn() -> i32,
}

const _: () = assert!(size_of::<Hazards>() == 248);

unsafe extern "C" {
    static feo_m1_hazards: Hazards;
}

struct Planes(u32);
impl Iterator for Planes {
    type Item = u32;
    #[inline]
    fn next(&mut self) -> Option<u32> {
        if self.0 == 0 {
            return None;
        }
        let k = self.0.trailing_zeros();
        self.0 &= self.0 - 1;
        Some(k)
    }
}

// Resolve targets are always stored, regardless of the source's store action.
unsafe fn plane(pass: Id, k: u32, stored: bool) -> Id {
    unsafe {
        let attachment = match k {
            0..8 => color_attachment(pass, k as usize),
            8..16 => {
                let color = color_attachment(pass, (k - 8) as usize);
                return send!(color, c"resolveTexture"; Id);
            }
            16 => send!(pass, c"depthAttachment"; Id),
            _ => send!(pass, c"stencilAttachment"; Id),
        };
        let texture = send!(attachment, c"texture"; Id);
        if stored && send!(attachment, c"storeAction"; u64) == 0 {
            return ptr::null_mut();
        }
        texture
    }
}

unsafe fn buffer_backed(mut texture: Id) -> bool {
    unsafe {
        while !texture.is_null() {
            if send!(texture, c"isSparse"; bool) || !send!(texture, c"buffer"; Id).is_null() {
                return true;
            }
            texture = send!(texture, c"parentTexture"; Id);
        }
        false
    }
}

#[derive(PartialEq, Eq)]
enum Insert {
    Existing,
    Added,
    Overflow,
}

fn note_tenant(tenants: &mut [Tenant; OWNERS], n: usize, next: Tenant) -> Insert {
    if let Some(current) = tenants[..n].iter_mut().find(|t| t.owner == next.owner) {
        if current.texture != next.texture {
            current.texture = ptr::null_mut();
        }
        Insert::Existing
    } else if n < OWNERS {
        tenants[n] = next;
        Insert::Added
    } else {
        Insert::Overflow
    }
}

unsafe fn tenant(h: &Hazards, texture: Id) -> Option<Tenant> {
    let mut base = ptr::null_mut();
    let owner = unsafe { (h.owner)(texture, &mut base) };
    (!owner.is_null()).then_some(Tenant {
        owner,
        texture: base,
    })
}

unsafe fn needs_flush(h: &Hazards, pass: Id, mask: u32) -> bool {
    unsafe {
        (h.sync)();
        if *h.owner_all != 0 {
            return true;
        }
        let n = *h.owner_count as usize;
        if n == 0 {
            return false;
        }
        Planes(mask & ATTACHMENTS).any(|k| {
            tenant(h, plane(pass, k, false)).is_some_and(|next| {
                (&*h.owners)[..n]
                    .iter()
                    .any(|t| t.owner == next.owner && t.texture != next.texture)
            })
        })
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn ad_note(pass: Id, mask: u32) {
    unsafe {
        let h = &feo_m1_hazards;
        let mut wrote = false;
        for k in Planes(mask & ATTACHMENTS) {
            let texture = plane(pass, k, true);
            if texture.is_null() {
                continue;
            }
            if buffer_backed(texture) {
                *h.owner_all = 1;
                *h.wrote_buffer = 1;
                *h.buffers = (*h.buffers).wrapping_add(1);
                wrote = true;
            } else if let Some(next) = tenant(h, texture) {
                match note_tenant(&mut *h.owners, *h.owner_count as usize, next) {
                    Insert::Added => *h.owner_count += 1,
                    Insert::Existing => (),
                    Insert::Overflow => {
                        *h.owner_all = 1;
                        *h.overflow = (*h.overflow).wrapping_add(1);
                    }
                }
                wrote = true;
            }
        }
        *h.wrote = (*h.wrote).wrapping_add(u64::from(wrote));
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn rpw_has(root: Id) -> i32 {
    unsafe {
        let h = &feo_m1_hazards;
        i32::from(*h.root_all != 0 || (&*h.roots)[..*h.root_count as usize].contains(&root))
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn rpw_note(pass: Id, mask: u32) {
    unsafe {
        let h = &feo_m1_hazards;
        if pass.is_null() || *h.root_all != 0 {
            return;
        }
        for k in Planes(mask & ATTACHMENTS) {
            let mut root = plane(pass, k, true);
            if root.is_null() {
                continue;
            }
            loop {
                let parent = send!(root, c"parentTexture"; Id);
                if parent.is_null() {
                    break;
                }
                root = parent;
            }
            if rpw_has(root) != 0 {
                continue;
            }
            *h.seen = 0;
            let n = *h.root_count as usize;
            if n == ROOTS {
                *h.root_all = 1;
                return;
            }
            (*h.roots)[n] = root;
            *h.root_count += 1;
        }
    }
}

unsafe fn full_entry(h: &Hazards, encoder: Id, visibility: u64) {
    unsafe {
        send!(encoder, c"barrierAfterQueueStages:beforeStages:visibilityOptions:",
            u64 => ALL_STAGES, u64 => ALL_STAGES, u64 => visibility; ());
        *h.primitive = 0;
        *h.wrote_buffer = 0;
        *h.root_count = 0;
        *h.root_all = 0;
        *h.seen = 0;
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_m1_entry(encoder: Id, pass: Id, clear_only: i32, mask: u32) {
    unsafe {
        let h = &feo_m1_hazards;
        let game = (h.game_mode)() != 0;
        if clear_only != 0 {
            *h.clear_relaxed = *h.last_relaxed;
        }
        let order = *h.game & 9;
        let defer = clear_only == 0 && *h.wrote_buffer == 0 && order == 1 && (h.defer)() != 0;
        if *h.last_relaxed != 0 && (clear_only != 0 || order == 0 || defer) && game {
            *h.skip = (*h.skip).wrapping_add(1);
            if defer {
                *h.primitive = 1;
            }
            let visibility = (h.visibility)();
            let need = needs_flush(h, pass, mask);
            let scoped = (h.scoped)() != 0;
            (h.dump)(pass, i32::from(need), 1);
            *h.need = (*h.need).wrapping_add(u64::from(need));
            *h.free = (*h.free).wrapping_add(u64::from(!need));
            let flush = need || !scoped;
            if flush {
                *h.owner_count = 0;
                *h.owner_all = 0;
            }
            *h.relaxed = 1;
            *h.flushed = i32::from(flush || visibility & ALIAS == 0);
            if visibility & ALIAS != 0 {
                if flush {
                    full_entry(h, encoder, visibility);
                } else {
                    *h.skipped = (*h.skipped).wrapping_add(1);
                }
            }
        } else {
            if game {
                (h.dump)(pass, 0, 0);
            }
            full_entry(h, encoder, (h.visibility)());
            *h.full = (*h.full).wrapping_add(1);
            *h.owner_count = 0;
            *h.owner_all = 0;
            *h.relaxed = 0;
            *h.flushed = 1;
        }
        if game {
            ad_note(pass, mask);
        }
        objc_storeStrong(h.descriptor, if game { pass } else { ptr::null_mut() });
        *h.mask = if game { mask } else { 0 };
        if clear_only == 0 {
            *h.game = 0;
        }
    }
}

// An argument table survives encoder changes. Rebinding a stream with the
// same address can skip the write, but a requested stride must match too.
#[repr(C)]
struct Tables {
    vertex: *const Id,
    fragment: *const Id,
    compute: *const Id,
    addresses: *mut u64,
    fragments: *mut u64,
    strides: *mut u32,
    valid: *mut u32,
    fragment_valid: *mut u32,
    stride_valid: *mut u32,
    dirty: *mut u32,
    set: *mut u64,
    skip: *mut u64,
    mesh_table: *mut i32,
    record: *const i32,
    mode: unsafe extern "C" fn() -> i32,
    flush_mesh: unsafe extern "C" fn(),
    real: unsafe extern "C" fn(Id) -> Id,
}
const _: () = assert!(size_of::<Tables>() == 136);
unsafe extern "C" {
    static feo_m1_tables: Tables;
}

unsafe fn set_address(table: Id, slot: usize, gpu: u64, stride: Option<u32>) {
    unsafe {
        let t = &feo_m1_tables;
        let record = *t.record;
        if record > 0 || (record < 0 && (t.mode)() != 0) {
            // The table itself outlives the command stream. Unlike a
            // pipeline state, this pointer is borrowed by the worker.
            let real = (t.real)(table) as u64;
            if let Some(s) = stride {
                emit(55, 0, [real, gpu, s as u64, slot as u64]);
            } else {
                emit(54, 0, [real, gpu, slot as u64]);
            }
        } else if let Some(s) = stride {
            send!(table, c"setAddress:attributeStride:atIndex:",
                u64 => gpu, usize => s as usize, usize => slot; ());
        } else {
            send!(table, c"setAddress:atIndex:", u64 => gpu, usize => slot; ());
        }
    }
}

#[inline]
unsafe fn vertex(slot: usize, gpu: u64, stride: Option<u32>) {
    unsafe {
        let t = &feo_m1_tables;
        check_address(gpu, c"vertex table slot", slot as isize);
        let bit = 1u32 << slot;
        if *t.valid & bit != 0
            && *t.addresses.add(slot) == gpu
            && stride.is_none_or(|s| *t.stride_valid & bit != 0 && *t.strides.add(slot) == s)
        {
            *t.skip = (*t.skip).wrapping_add(1);
            return;
        }
        set_address(*t.vertex, slot, gpu, stride);
        *t.addresses.add(slot) = gpu;
        *t.valid |= bit;
        if let Some(s) = stride {
            *t.strides.add(slot) = s;
            *t.stride_valid |= bit;
        } else {
            *t.stride_valid &= !bit;
        }
        *t.set = (*t.set).wrapping_add(1);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn enc_r_vbuf_vb(_: Id, slot: usize, gpu: u64) {
    unsafe { vertex(slot, gpu, None) };
}
#[unsafe(no_mangle)]
unsafe extern "C" fn enc_r_vbuf_vb_s(_: Id, slot: usize, gpu: u64, stride: u32) {
    unsafe { vertex(slot, gpu, Some(stride)) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn enc_r_vbuf(_: Id, slot: usize, gpu: u64) {
    unsafe {
        // Streams 0..13 use slots 16..29. Streams 14 and 15 stay in
        // their own slots. Non-stream writes invalidate either mapping.
        if (14..=29).contains(&slot) {
            *feo_m1_tables.dirty |= 1 << (slot & 15);
        }
        vertex(slot, gpu, None);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn enc_r_args(encoder: Id, stage: u64, gpu: u64, slot: usize) {
    unsafe {
        if stage == 1 {
            enc_r_vbuf(encoder, slot, gpu);
            return;
        }
        let t = &feo_m1_tables;
        let bit = 1u32 << slot;
        check_address(gpu, c"fragment table slot", slot as isize);
        if *t.fragment_valid & bit != 0 && *t.fragments.add(slot) == gpu {
            return;
        }
        // Pending mesh draws must see their original fragment addresses.
        (t.flush_mesh)();
        *t.fragments.add(slot) = gpu;
        *t.fragment_valid |= bit;
        set_address(*t.fragment, slot, gpu, None);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn enc_r_mesh_table(encoder: Id) {
    unsafe {
        let t = &feo_m1_tables;
        if *t.mesh_table == 0 {
            send!(encoder, c"setArgumentTable:atStages:", Id => *t.vertex, u64 => 16; ());
            *t.mesh_table = 1;
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn enc_c_args(_: Id, gpu: u64, slot: usize) {
    unsafe {
        check_address(gpu, c"compute table slot", slot as isize);
        set_address(*feo_m1_tables.compute, slot, gpu, None);
    }
}

// A command allocator may serve several submissions within one frame. Its
// storage cannot be reset on an early shared-event wake: only actual command
// feedback proves all of its buffers have finished.
const ALLOCATORS: usize = 8;
const SHARE: u64 = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Choice {
    Share(usize),
    Reuse(usize),
    Grow(usize),
    Wait(usize),
}

fn choose_allocator(fences: &[u64], completed: u64, shared: Option<usize>) -> Choice {
    if let Some(current) = shared {
        return Choice::Share(current);
    }
    let mut oldest = 0;
    for (index, &fence) in fences.iter().enumerate() {
        if fence <= completed {
            return Choice::Reuse(index);
        }
        if fence < fences[oldest] {
            oldest = index;
        }
    }
    if fences.len() < ALLOCATORS {
        Choice::Grow(fences.len())
    } else {
        Choice::Wait(oldest)
    }
}

fn histogram(bytes: u64) -> usize {
    ((bytes >> 22).checked_ilog2().map_or(0, |n| n + 1) as usize).min(6)
}

#[repr(C)]
struct Allocators {
    objects: *mut Id,
    device: *const Id,
    command: *const Id,
    fences: *const u64,
    count: *mut i32,
    current: *mut i32,
    used: *mut i32,
    frame: *mut u64,
    shared: *mut u64,
    shares: *mut u64,
    waits: *mut u64,
    grown: *mut u64,
    completed: *const AtomicU64,
    current_frame: *const AtomicU64,
    samples: *mut u64,
    total: *mut u64,
    maximum: *mut u64,
    histogram: *mut u64,
    encoders: *const u64,
    encoders_start: *mut u64,
    draws: *const u64,
    draws_start: *mut u64,
    largest: *mut u64,
    large_encoders: *mut u64,
    large_draws: *mut u64,
    last: *mut u64,
    level: unsafe extern "C" fn() -> i32,
    wait: unsafe extern "C" fn(u64),
}

impl Allocators {
    unsafe fn replace(&self, index: usize, growing: bool) {
        unsafe {
            let descriptor =
                send!(objc_getClass(c"MTL4CommandAllocatorDescriptor".as_ptr()), c"new"; Id);
            if growing {
                let label = format!("nvn-mtl allocator {index}\0");
                let name = send!(objc_getClass(c"NSString".as_ptr()), c"stringWithUTF8String:",
                    Text => label.as_ptr().cast(); Id);
                send!(descriptor, c"setLabel:", Id => name; ());
            }
            let mut error = ptr::null_mut();
            let error_out = if growing {
                &raw mut error
            } else {
                ptr::null_mut()
            };
            let allocator = send!(*self.device, c"newCommandAllocatorWithDescriptor:error:",
                Id => descriptor, *mut Id => error_out; Id);
            objc_release(descriptor);
            objc_storeStrong(self.objects.add(index), allocator);
            objc_release(allocator);
            if growing && allocator.is_null() {
                let message = send!(error, c"localizedDescription"; Id);
                dm_log(
                    c"[dm] [nvn-mtl] FATAL failed to create a new MTL4CommandAllocator: %s"
                        .as_ptr(),
                    send!(message, c"UTF8String"; Text),
                );
                std::process::abort();
            }
        }
    }

    unsafe fn measure(&self, index: usize) {
        unsafe {
            let object = *self.objects.add(index);
            let bytes = send!(object, c"allocatedSize"; u64);
            if bytes != 0 {
                *self.samples = (*self.samples).wrapping_add(1);
                *self.total = (*self.total).wrapping_add(bytes);
                *self.maximum = (*self.maximum).max(bytes);
                let bin = self.histogram.add(histogram(bytes));
                *bin = (*bin).wrapping_add(1);
            }
            let previous = *self.objects.add(*self.current as usize);
            let prior = send!(previous, c"allocatedSize"; u64);
            if prior > *self.largest {
                *self.largest = prior;
                *self.large_encoders = (*self.encoders).wrapping_sub(*self.encoders_start);
                *self.large_draws = (*self.draws).wrapping_sub(*self.draws_start);
            }
            *self.encoders_start = *self.encoders;
            *self.draws_start = *self.draws;
            // Release the backing storage before dropping the old allocator.
            send!(object, c"reset"; ());
            self.replace(index, false);
            *self.last = 0;
        }
    }

    unsafe fn begin(&self) {
        unsafe {
            let completed = (*self.completed).load(Acquire);
            let frame = (*self.current_frame).load(SeqCst);
            let measure = (self.level)() == 2;
            let share = *self.used != 0 && *self.frame == frame && *self.shared < SHARE && !measure;
            let fences = core::slice::from_raw_parts(self.fences, *self.count as usize);
            let index = match choose_allocator(
                fences,
                completed,
                share.then_some(*self.current as usize),
            ) {
                Choice::Share(i) | Choice::Reuse(i) => i,
                Choice::Grow(i) => {
                    self.replace(i, true);
                    *self.count += 1;
                    *self.grown = (*self.grown).wrapping_add(1);
                    i
                }
                Choice::Wait(i) => {
                    *self.waits = (*self.waits).wrapping_add(1);
                    (self.wait)(fences[i]);
                    i
                }
            };
            if measure {
                self.measure(index);
            }
            *self.current = index as i32;
            let allocator = *self.objects.add(index);
            if share {
                *self.shared += 1;
                *self.shares = (*self.shares).wrapping_add(1);
            } else {
                send!(allocator, c"reset"; ());
                *self.frame = frame;
                *self.shared = 1;
                *self.used = 1;
            }
            send!(*self.command, c"beginCommandBufferWithAllocator:", Id => allocator; ());
        }
    }
}

#[repr(C)]
struct Submission {
    serial: *mut u64,
    published: *mut AtomicU64,
    segment: *mut u32,
    work: *mut i32,
    need: *mut i32,
    tiled: *mut i32,
    done: *const AtomicU64,
    fence: *const AtomicU64,
    kept: *mut i32,
    kept_count: *mut i32,
    kept_serials: *mut u64,
    clock: *mut Id,
    retired: unsafe extern "C" fn(),
    sync: unsafe extern "C" fn(),
    put_clock: unsafe extern "C" fn(Id),
    cut: unsafe extern "C" fn(),
    drain: unsafe extern "C" fn() -> i32,
    trim: unsafe extern "C" fn(),
    probe: unsafe extern "C" fn(),
    tick: unsafe extern "C" fn(),
    spare_trim: unsafe extern "C" fn(i32, *mut u32) -> u64,
    movie_trim: unsafe extern "C" fn(i32),
    write_trim: unsafe extern "C" fn(i32),
    pressure: unsafe extern "C" fn(),
    sweep: unsafe extern "C" fn(),
    cache: unsafe extern "C" fn(),
    claim: unsafe extern "C" fn(),
    command: unsafe extern "C" fn(),
    complete: unsafe extern "C" fn(),
}

const _: () = {
    assert!(size_of::<Allocators>() == 224);
    assert!(size_of::<Submission>() == 232);
};

unsafe extern "C" {
    static feo_m1_allocators: Allocators;
    static feo_m1_submission: Submission;
    fn mtl_init();
    fn mtl_prepare();
    fn nvn_shadow_trim(done: u64, current: u64, idle: u64) -> u64;
    fn nvn_shadow_sub_begin(fence: u64, serial: u64);
    fn nvn_dirty_touch();
    fn own_note(serial: u64);
    fn treg_sparse_notes();
    fn treg_sampled_pkg_notes(full: i32);
    fn movie_kept_flush();
}

#[unsafe(no_mangle)]
unsafe extern "C" fn pkg_kept_add(serial: u64) {
    unsafe {
        let s = &feo_m1_submission;
        *s.kept = 1;
        let count = *s.kept_count;
        if count < 0 || serial == 0 {
            return;
        }
        let active = core::slice::from_raw_parts(s.kept_serials, count as usize);
        if active.contains(&serial) {
            return;
        }
        if count < 64 {
            s.kept_serials.add(count as usize).write(serial);
            *s.kept_count += 1;
        } else {
            *s.kept_count = -1;
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_sub_begin() {
    unsafe {
        let s = &feo_m1_submission;
        mtl_init();
        let serial = (*s.serial).wrapping_add(1);
        *s.serial = serial;
        (*s.published).store(serial, Relaxed);
        *s.segment = 0;
        *s.work = 0;
        *s.need = 1;
        *s.tiled = 0;
        // Synchronize CPU writes through sparse mappings before looking at
        // any texture or shader. Retire only completed idle snapshots.
        (s.retired)();
        (s.sync)();
        if serial & 63 == 0 {
            nvn_shadow_trim((*s.done).load(SeqCst), serial, 256);
        }
        nvn_shadow_sub_begin((*s.fence).load(SeqCst).wrapping_add(1), serial);
        treg_sparse_notes();
        let mut full = 0;
        if *s.kept != 0 {
            *s.kept = 0;
            if *s.kept_count < 0 {
                nvn_dirty_touch();
                full = 1;
            } else {
                for i in 0..*s.kept_count {
                    own_note(*s.kept_serials.add(i as usize));
                }
            }
            *s.kept_count = 0;
        }
        (s.put_clock)(*s.clock);
        *s.clock = ptr::null_mut();
        treg_sampled_pkg_notes(full);
        movie_kept_flush();
        (s.cut)();
        (s.drain)();
        (s.trim)();
        (s.probe)();
        (s.tick)();
        (s.spare_trim)(0, ptr::null_mut());
        (s.movie_trim)(0);
        (s.write_trim)(0);
        (s.pressure)();
        (s.sweep)();
        (s.cache)();
        mtl_prepare();
        (s.claim)();
        (s.command)();
        feo_m1_allocators.begin();
        (s.complete)();
    }
}

// Conditional rendering reads command-ordered reports. Until the first note,
// use the guest-memory fallback without allocating a table. GPU writes do
// not advance the CPU mutation epoch used to deduplicate storage writes.
type Fallback = unsafe extern "C" fn(u64, u32, *mut u8) -> u8;
#[repr(C)]
struct Reports {
    table: *mut Id,
    epoch: *mut u64,
    complete: *const AtomicU64,
    fallback: Fallback,
}

unsafe extern "C" {
    static feo_m1_reports: Reports;
    fn feo_rc_new(complete: *const AtomicU64, fallback: Fallback) -> Id;
    fn feo_rc_drop(table: Id);
    fn feo_rc_commit(table: Id, fence: u64);
    fn feo_rc_note(table: Id, addr: u64, kind: i32, value: u64);
    fn feo_rc_value(table: Id, addr: u64, out: *mut u64) -> i32;
    fn feo_rc_source(table: Id, addr: u64, n: u32, out: *mut u8, unreliable: *mut i32) -> u8;
    fn feo_rc_write(table: Id, dst: u64, n: u64, data: *const u8, period: u32, src: u64);
    fn feo_rc_gpu_write(table: Id, dst: u64, n: u64);
    fn feo_rc_ranges(table: Id, starts: *const u64, ends: *const u64, count: i32);
}

unsafe fn advance(epoch: *mut u64) {
    unsafe { *epoch = (*epoch).wrapping_add(1) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn rc_source(addr: u64, n: u32, out: *mut u8, unreliable: *mut i32) -> u8 {
    unsafe {
        let r = &feo_m1_reports;
        if (*r.table).is_null() {
            (r.fallback)(addr, n, out)
        } else {
            feo_rc_source(*r.table, addr, n, out, unreliable)
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn rc_forget() {
    unsafe {
        let r = &feo_m1_reports;
        feo_rc_drop(*r.table);
        *r.table = ptr::null_mut();
        advance(r.epoch);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn rc_commit(fence: u64) {
    unsafe {
        let table = *feo_m1_reports.table;
        if !table.is_null() {
            feo_rc_commit(table, fence);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn rc_note_val(addr: u64, kind: i32, value: u64) {
    unsafe {
        let r = &feo_m1_reports;
        if (*r.table).is_null() {
            *r.table = feo_rc_new(r.complete, r.fallback);
        }
        feo_rc_note(*r.table, addr, kind, value);
        advance(r.epoch);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn rc_note(addr: u64, kind: i32) {
    unsafe { rc_note_val(addr, kind, 0) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn rc_value(addr: u64, out: *mut u64) -> i32 {
    unsafe {
        let r = &feo_m1_reports;
        if !(*r.table).is_null() {
            return feo_rc_value(*r.table, addr, out);
        }
        let mut value = 0u64;
        if (r.fallback)(addr, 8, (&raw mut value).cast()) != 255 {
            return 0;
        }
        out.write(value);
        1
    }
}

unsafe fn report_write(dst: u64, n: u64, data: *const u8, period: u32, src: u64) {
    unsafe {
        let r = &feo_m1_reports;
        if !(*r.table).is_null() {
            feo_rc_write(*r.table, dst, n, data, period, src);
        }
        advance(r.epoch);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn rc_write(dst: u64, n: u64, data: *const u8, period: u32) {
    unsafe { report_write(dst, n, data, period, 0) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn rc_copy(src: u64, dst: u64, n: u64) {
    if src != dst {
        unsafe { report_write(dst, n, ptr::null(), 0, src) };
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn rc_gpu_write(dst: u64, n: u64) {
    unsafe {
        let table = *feo_m1_reports.table;
        if !table.is_null() {
            feo_rc_gpu_write(table, dst, n);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn rc_gpu_write_ranges(starts: *const u64, ends: *const u64, count: i32) {
    unsafe {
        let table = *feo_m1_reports.table;
        if !table.is_null() {
            feo_rc_ranges(table, starts, ends, count);
        }
    }
}

// The interval insertion and lookup kernels live in metal_pending. This is
// the replay side: keep per-submission generations and physical aliases in
// sync with inline updates, and expose bytes only from a covering update.
#[repr(C)]
struct Update {
    lo: u64,
    offset: usize,
    buffer: Id,
    cpu: *const u8,
}
#[repr(C)]
struct Pending {
    lo: *mut u64,
    hi: *mut u64,
    kind: *mut u8,
    updates: *mut u32,
    descriptors: *mut Update,
    nodes: Id,
    indices: *mut i32,
    min: u64,
    max: u64,
    len: i32,
    capacity: i32,
    node_len: i32,
    node_capacity: i32,
    over: i32,
    levels: u32,
    generation: u32,
    heads: [i32; 8192],
    tags: [u32; 8192],
}

#[repr(C)]
struct Storage {
    pages: *mut [u8; 16],
    list: *mut u32,
    capacity: u32,
    shift: u32,
    count: u32,
    over: i32,
    wide: Id,
    wide_count: i32,
    wide_capacity: i32,
    wide_fence: u64,
}

#[repr(C)]
struct Writes {
    pending: *mut Pending,
    storage: *mut Storage,
    scratch: Id,
    reports: *mut i32,
    updates: *mut i32,
    read_epoch: *mut u64,
    handle_epoch: *mut u64,
    reset: unsafe extern "C" fn(),
}
const _: () = {
    assert!(size_of::<Reports>() == 32);
    assert!(size_of::<Writes>() == 64);
    assert!(size_of::<Pending>() == 65640);
    assert!(core::mem::offset_of!(Pending, heads) == 100);
    assert!(size_of::<Update>() == 32);
    assert!(size_of::<Storage>() == 56);
};
unsafe extern "C" {
    static feo_m1_encoder_writes: Writes;
    fn feo_sbw_slot(storage: *mut Storage, generation: u32, page: u64, add: i32) -> i32;
    fn feo_sbw_hits(storage: *const Storage, generation: u32, lo: u64, hi: u64, exact: i32) -> i32;
    fn feo_sbw_record(
        storage: *mut Storage,
        scratch: Id,
        generation: u32,
        lo: u64,
        n: u64,
        source: i32,
    ) -> i32;
    fn feo_pend_put(p: *mut Pending, lo: u64, n: u64, kind: i32, epoch: *mut u64) -> i32;
    fn feo_pend_last(p: *const Pending, lo: u64, n: u64) -> i32;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sbw_slot(page: u64, add: i32) -> i32 {
    unsafe {
        let w = &feo_m1_encoder_writes;
        feo_sbw_slot(w.storage, (*w.pending).generation, page, add)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sbw_record_range(lo: u64, n: u64, source: i32) -> i32 {
    unsafe {
        let w = &feo_m1_encoder_writes;
        feo_sbw_record(w.storage, w.scratch, (*w.pending).generation, lo, n, source)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sbw_hits(lo: u64, hi: u64) -> i32 {
    unsafe {
        let w = &feo_m1_encoder_writes;
        feo_sbw_hits(w.storage, (*w.pending).generation, lo, hi, 0)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sbw_hits_exact(lo: u64, hi: u64) -> i32 {
    unsafe {
        let w = &feo_m1_encoder_writes;
        feo_sbw_hits(w.storage, (*w.pending).generation, lo, hi, 1)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn pend_reset() {
    unsafe {
        let w = &feo_m1_encoder_writes;
        *w.reports = 0;
        *w.updates = 0;
        let p = w.pending;
        (*p).len = 0;
        (*p).over = 0;
        (*p).node_len = 0;
        (*p).levels = 0;
        (*p).min = 0;
        (*p).max = 0;
        let s = w.storage;
        (*s).count = 0;
        (*s).over = 0;
        (*s).wide_count = 0;
        (*s).wide_fence = 0;
        (w.reset)();
        advance(w.read_epoch);
        advance(w.handle_epoch);
        (*p).generation = (*p).generation.wrapping_add(1);
        if (*p).generation == 0 {
            (*p).tags.fill(0);
            if !(*s).pages.is_null() {
                (*s).pages.write_bytes(0, (*s).capacity as usize);
            }
            (*p).generation = 1;
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn pend_put(dst: u64, n: u64, kind: i32) -> i32 {
    unsafe {
        let w = &feo_m1_encoder_writes;
        feo_pend_put(w.pending, dst, n, kind, w.handle_epoch)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn pend_chains(addr: u64, last: u64) -> i32 {
    let levels = unsafe { (*feo_m1_encoder_writes.pending).levels };
    if levels == 0 {
        return 1;
    }
    let shift = 12 + 3 * levels.trailing_zeros();
    i32::from((last >> shift).wrapping_sub(addr >> shift) < 8)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn pend_last(addr: u64, n: u64) -> i32 {
    unsafe { feo_pend_last(feo_m1_encoder_writes.pending, addr, n) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn pend_hits(addr: u64, n: u64) -> i32 {
    i32::from(unsafe { pend_last(addr, n) } != -1)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn pend_read_at(
    index: i32,
    addr: u64,
    n: u64,
    out: *mut u8,
    kind: *mut i32,
) -> i32 {
    unsafe {
        if index < 0 {
            *kind = 0;
            return 0;
        }
        let p = feo_m1_encoder_writes.pending;
        let i = index as usize;
        *kind = *(*p).kind.add(i) as i32;
        let update = *(*p).updates.add(i);
        let high = *(*p).hi.add(i);
        if update == 0 || addr < *(*p).lo.add(i) || addr > high || n > high - addr {
            return 0;
        }
        let descriptor = &*(*p).descriptors.add(update as usize - 1);
        let cpu = if descriptor.cpu.is_null() {
            send!(descriptor.buffer, c"contents"; *const u8).add(descriptor.offset)
        } else {
            descriptor.cpu
        };
        ptr::copy_nonoverlapping(cpu.add((addr - descriptor.lo) as usize), out, n as usize);
        1
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn pend_read(addr: u64, n: u64, out: *mut u8, kind: *mut i32) -> i32 {
    unsafe { pend_read_at(pend_last(addr, n), addr, n, out, kind) }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct WriteKey {
    lo: u64,
    n: u64,
    serial: u64,
    fence: u64,
    report: u64,
    drain: u64,
    vertex: u64,
    args: u64,
    generation: u32,
    shadow: u8,
}

impl WriteKey {
    // Argument updates need another UBO invalidation check, even if the
    // range and all other replay epochs match a previous storage write.
    fn covers(self, request: Self) -> bool {
        self.generation == request.generation
            && self.serial == request.serial
            && self.lo == request.lo
            && self.n == request.n
            && self.fence == request.fence
            && self.report == request.report
            && self.drain == request.drain
            && self.vertex == request.vertex
            && (request.shadow == 0 || self.shadow != 0)
    }
}

#[repr(C)]
struct Changes {
    keys: *mut [WriteKey; 4],
    next: *mut u32,
    serial: *const u64,
    fence: *const AtomicU64,
    drain: *const u64,
    vertex: *const u64,
    args: *const u64,
    short: *const u64,
    generation: *mut u32,
    draw: unsafe extern "C" fn(u64, u64),
    conversion: unsafe extern "C" fn(u64, u64),
    shadow: unsafe extern "C" fn(u64, u64),
    dirty: unsafe extern "C" fn(u64, u64) -> i32,
    index: unsafe extern "C" fn(u64, u64),
    trust: unsafe extern "C" fn(u64, u64, i32),
}
const _: () = {
    assert!(size_of::<WriteKey>() == 72);
    assert!(size_of::<Changes>() == 120);
};

unsafe extern "C" {
    static feo_m1_changes: Changes;
    fn mtl_ub_snap_mode() -> i32;
}

impl Changes {
    unsafe fn key(&self, lo: u64, n: u64, shadow: i32) -> WriteKey {
        unsafe {
            WriteKey {
                lo,
                n,
                serial: *self.serial,
                fence: (*self.fence).load(SeqCst),
                report: *feo_m1_reports.epoch,
                drain: *self.drain,
                vertex: *self.vertex,
                args: *self.args,
                generation: (*feo_m1_encoder_writes.pending).generation,
                shadow: u8::from(shadow != 0),
            }
        }
    }

    unsafe fn invalidate(&self, lo: u64, n: u64) -> bool {
        unsafe {
            if mtl_ub_snap_mode() == 0 && *self.short == 0 {
                return true;
            }
            if n == 0 {
                (self.dirty)(0, u64::MAX) != 0
            } else {
                (self.dirty)(lo, lo.saturating_add(n)) != 0
            }
        }
    }
}

unsafe fn advance_reads(w: &Writes) {
    unsafe {
        advance(w.read_epoch);
        advance(w.handle_epoch);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sbw_note_inner(lo: u64, n: u64, source: i32, shadow: i32) {
    unsafe {
        let w = &feo_m1_encoder_writes;
        let c = &feo_m1_changes;
        if source == 1 && n != 0 && (*w.storage).over == 0 {
            let key = c.key(lo, n, shadow);
            if let Some(i) = (*c.keys).iter().position(|entry| entry.covers(key)) {
                if (*c.keys)[i].args != key.args {
                    let hit = c.invalidate(lo, n);
                    (*c.keys)[i].args = *c.args;
                    if hit {
                        advance_reads(w);
                    }
                }
                return;
            }
        }
        let added = sbw_record_range(lo, n, source) != 0;
        if source != 1 {
            return;
        }
        rc_gpu_write(lo, n);
        (c.draw)(lo, n);
        (c.conversion)(lo, n);
        if n != 0 && shadow != 0 {
            (c.shadow)(lo, n);
        }
        let hit = c.invalidate(lo, n);
        if added {
            *c.generation = (*c.generation).wrapping_add(1);
        }
        if added || hit {
            advance_reads(w);
        }
        if n != 0 && (*w.storage).over == 0 {
            let index = (*c.next & 3) as usize;
            *c.next = (*c.next).wrapping_add(1);
            (*c.keys)[index] = c.key(lo, n, shadow);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn pend_add(dst: u64, n: u64, kind: i32) -> i32 {
    unsafe {
        let c = &feo_m1_changes;
        (c.index)(dst, n);
        (c.draw)(dst, n.max(1));
        (c.trust)(dst, n, 0);
        if n != 0 {
            (c.dirty)(dst, dst.saturating_add(n));
        }
        pend_put(dst, n, kind)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn pend_backing(lo: u64, n: u64) {
    unsafe {
        let p = feo_m1_encoder_writes.pending;
        if (*p).len <= 0 {
            return;
        }
        let i = (*p).len as usize - 1;
        if *(*p).lo.add(i) > lo || lo.wrapping_add(n) > *(*p).hi.add(i) {
            (feo_m1_changes.index)(lo, n);
            // The virtual write alone owns the inline bytes. The physical
            // alias only marks an overlapping copy, never an update.
            pend_put(lo, n, (*(*p).kind.add(i)).max(2) as i32);
        }
    }
}

const ADDRESS_MASK: u64 = (1 << 45) - 1;

#[unsafe(no_mangle)]
extern "C" fn ucb_handle(addr: u64, size: u64) -> u64 {
    let blocks = (size.wrapping_add(15) >> 4).min((1 << 19) - 1);
    ((addr >> 4) & ADDRESS_MASK) | (blocks << 45)
}

#[unsafe(no_mangle)]
extern "C" fn ucb_handle_addr(value: u64) -> u64 {
    if value >> 45 != 0 {
        (value & ADDRESS_MASK) << 4
    } else {
        value
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sbw_len(size: u64, buffer: Id, offset: u64) -> u64 {
    if size != 0 {
        size
    } else {
        unsafe { send!(buffer, c"length"; u64).saturating_sub(offset) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_reservation_is_bounded_for_every_frame_size() {
        for n in 0..=LIMIT {
            let hint = label_hint(n);
            assert!((MIN_LABELS..=LIMIT).contains(&hint));
            assert!(hint.is_power_of_two() && hint >= n);
            assert!(hint == MIN_LABELS || hint / 2 < n);
        }
        assert_eq!(label_hint(usize::MAX), LIMIT);
    }

    #[test]
    fn allocator_order_is_stable_and_waits_only_at_capacity() {
        let mut state = 0x59bb_9230_u64;
        for round in 0..4096 {
            let mut fences = [0; ALLOCATORS];
            for value in &mut fences {
                state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
                *value = 1 + (state >> 60);
            }
            let count = round % (ALLOCATORS + 1);
            let span = &fences[..count];
            let completed = if round % 2 == 0 { 0 } else { round as u64 % 17 };
            let shared = (count > 0 && round % 5 == 0).then_some(count.saturating_sub(1));
            let expected = if let Some(i) = shared {
                Choice::Share(i)
            } else if let Some(i) = span.iter().position(|&v| v <= completed) {
                Choice::Reuse(i)
            } else if count < ALLOCATORS {
                Choice::Grow(count)
            } else {
                Choice::Wait((0..count).min_by_key(|&i| span[i]).unwrap())
            };
            assert_eq!(choose_allocator(span, completed, shared), expected);
            let size = state >> (round % 64);
            let bucket = (0..6).take_while(|&i| size >= (4u64 << 20) << i).count();
            assert_eq!(histogram(size), bucket);
        }
    }

    #[test]
    fn profile_slot_rotation_and_timestamp_gaps() {
        for round in 0..2048 {
            let last = (round / 16) % 5 - 1;
            let mask = round & 15;
            let next = select_slot(last, |i| mask & (1 << i) != 0);
            let expected = (1..=4)
                .map(|offset| (offset + last) as usize % 4)
                .find(|&i| mask & (1 << i) == 0);
            assert_eq!(next, expected);
            let tick = round as u64 + 1;
            let times = [
                [tick + 2, tick + 4],
                [0, tick],
                [tick, tick + 6],
                [tick, tick - 1],
            ];
            let sample = summarize(&times, 1e6);
            assert_eq!((sample.base, sample.missing), (tick + 2, 2));
            assert_eq!((sample.sum_ms, sample.span_ms), (8.0, 6.0));
            assert_eq!(enabled(0, 0, 7, tick as i64), tick.is_multiple_of(7));
        }
        let mut quiet = 0;
        for i in 0..1801 {
            assert_eq!(quiet_frame(1.0, 0.5, 0, &mut quiet), i % 600 != 0);
            assert!(!quiet_frame(1.0, 0.5, 1, &mut quiet));
        }
    }

    #[test]
    fn owner_overflow_and_multiple_tenants() {
        let mut owners = [Tenant::default(); OWNERS];
        for i in 1..=512 {
            let texture = ptr::without_provenance_mut(i);
            let next = Tenant {
                owner: texture,
                texture,
            };
            let n = (i - 1).min(OWNERS);
            let result = note_tenant(&mut owners, n, next);
            if i <= OWNERS {
                assert!(result == Insert::Added);
                assert!(note_tenant(&mut owners, i, next) == Insert::Existing);
                let alias = Tenant {
                    texture: ptr::without_provenance_mut(i + OWNERS),
                    ..next
                };
                assert!(note_tenant(&mut owners, i, alias) == Insert::Existing);
                assert!(owners[i - 1].texture.is_null());
            } else {
                assert!(result == Insert::Overflow);
            }
            let mask = (i as u32).wrapping_mul(0x9e3779b9);
            assert!(Planes(mask & ATTACHMENTS).eq((0..18).filter(|k| mask & (1 << k) != 0)));
        }
    }

    #[test]
    fn storage_epoch_and_shadow_coverage() {
        let known = WriteKey {
            lo: 0x1000,
            n: 4096,
            ..Default::default()
        };
        for i in 0..1024 {
            let mut entry = known;
            let mut request = known;
            request.report = i & 1;
            request.fence = i & 2;
            request.vertex = i & 4;
            request.generation = (i & 8) as u32;
            request.drain = i & 16;
            request.serial = i & 32;
            request.args = i & 64;
            request.shadow = u8::from(i & 128 != 0);
            entry.shadow = u8::from(i & 256 != 0);
            request.lo += i & 512;
            assert_eq!(
                entry.covers(request),
                i & 575 == 0 && (i & 128 == 0 || i & 256 != 0)
            );
        }
    }
}
