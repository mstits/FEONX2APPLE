// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Vulkan command pool ownership and recording for the Metal replay loop.
//! All handles belong to the same 64-bit address space. Vulkan requires
//! external synchronization of a pool and its command buffers while recording.
#![allow(non_snake_case)] // Preserve the checked PFN names in the host import table.
use std::{
    ffi::c_void,
    mem::{MaybeUninit, offset_of, size_of},
    ptr::{self, null, null_mut},
    sync::atomic::{AtomicI32, Ordering},
};

type Handle = *mut c_void;
type Input = *const c_void;
type Rect = [u32; 4];
// A depth/stencil clear may initialize only part of the VkClearValue union.
type Clear = MaybeUninit<[u32; 4]>;
type Cb = *mut CommandBuffer;
type Ds = *mut DescriptorSet;
const MAX_VIEWPORTS: u32 = 16;

unsafe extern "C" {
    fn free(p: Handle);
    fn realloc(p: Handle, size: usize) -> Handle;
    fn feo_vk_record_alloc(size: usize) -> Handle;
    fn feo_vk_record_oom(cap: usize) -> !;
    fn feo_vk_record_fan();
    fn feo_vk_record_snapshot(out: Handle, prev: Handle, count: u32);
    fn feo_vk_record_diagnostic(kind: u32, a: u32, b: u32);
    fn feo_vk_next_set_gen() -> u64;
    fn feo_vk_set_release_contents(set: Handle);
    fn feo_vk_write_descriptors(set: Handle, write: Input);
    fn feo_vk_write_template(set: Handle, template: Handle, data: Input);
}

#[repr(C)]
struct Attachment {
    flags: u32,
    format: u32,
    samples: u32,
    load: u32,
    store: u32,
    stencil_load: u32,
    stencil_store: u32,
    initial: u32,
    final_layout: u32,
}
#[repr(C)]
struct AttachmentRef {
    attachment: i32,
    layout: u32,
}
#[repr(C)]
struct Subpass {
    flags: u32,
    point: u32,
    n_inputs: u32,
    inputs: *const AttachmentRef,
    n_colors: u32,
    colors: *const AttachmentRef,
    resolves: *const AttachmentRef,
    depth: *const AttachmentRef,
    n_preserved: u32,
    preserved: *const u32,
}
#[repr(C)]
struct PassInfo {
    ty: u32,
    next: Input,
    flags: u32,
    count: u32,
    attachments: *const Attachment,
    n_passes: u32,
    passes: *const Subpass,
    n_deps: u32,
    deps: Input,
}
#[repr(C)]
struct FramebufferInfo {
    ty: u32,
    next: Input,
    flags: u32,
    pass: Handle,
    count: u32,
    views: *const Handle,
    width: u32,
    height: u32,
    layers: u32,
}
#[repr(C)]
struct RenderPass {
    count: u32,
    n_colors: u32,
    attachments: [[u32; 5]; 16],
    colors: [i32; 8],
    resolves: [i32; 8],
    depth: i32,
}
#[repr(C)]
struct Framebuffer {
    count: u32,
    width: u32,
    height: u32,
    layers: u32,
    views: [Handle; 16],
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCreateRenderPass(
    _: Handle,
    info: *const PassInfo,
    _: Input,
    out: *mut *mut RenderPass,
) -> i32 {
    unsafe {
        let info = &*info;
        if info.count > 16 || info.n_passes == 0 {
            feo_vk_record_diagnostic(0, info.count, info.n_passes);
            return -1;
        }
        if info.n_passes > 1 {
            feo_vk_record_diagnostic(1, info.n_passes, 0);
        }
        let pass = &mut *feo_vk_record_alloc(size_of::<RenderPass>()).cast::<RenderPass>();
        pass.count = info.count;
        for (i, dst) in pass.attachments[..info.count as usize]
            .iter_mut()
            .enumerate()
        {
            let a = &*info.attachments.add(i);
            *dst = [a.format, a.load, a.stencil_load, a.store, a.stencil_store];
        }
        let sub = &*info.passes;
        pass.n_colors = sub.n_colors.min(8);
        // VK_ATTACHMENT_UNUSED is UINT32_MAX, stored here as signed -1.
        for i in 0..pass.n_colors as usize {
            pass.colors[i] = (*sub.colors.add(i)).attachment;
            pass.resolves[i] = if sub.resolves.is_null() {
                -1
            } else {
                (*sub.resolves.add(i)).attachment
            };
        }
        pass.depth = sub.depth.as_ref().map_or(-1, |a| a.attachment);
        if sub.n_inputs != 0 {
            feo_vk_record_diagnostic(2, 0, 0);
        }
        out.write(pass);
        0
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkDestroyRenderPass(_: Handle, pass: Handle, _: Input) {
    unsafe { free(pass) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCreateFramebuffer(
    _: Handle,
    info: *const FramebufferInfo,
    _: Input,
    out: *mut *mut Framebuffer,
) -> i32 {
    unsafe {
        let info = &*info;
        if info.count > 16 {
            feo_vk_record_diagnostic(3, info.count, 0);
            return -1;
        }
        let fb = &mut *feo_vk_record_alloc(size_of::<Framebuffer>()).cast::<Framebuffer>();
        fb.count = info.count;
        fb.width = info.width;
        fb.height = info.height;
        fb.layers = info.layers;
        if info.count != 0 {
            ptr::copy_nonoverlapping(info.views, fb.views.as_mut_ptr(), info.count as usize);
        }
        out.write(fb);
        0
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkDestroyFramebuffer(_: Handle, fb: Handle, _: Input) {
    unsafe { free(fb) }
}

// Prefix only. The rest of the descriptor layout is private to vk_desc.
#[repr(C)]
struct SetLayout {
    refs: AtomicI32,
    count: u32,
    total: u32,
    n_dynamic: u32,
    flags: u32,
}
#[repr(C)]
struct PipelineLayout {
    count: u32,
    push_size: u32,
    layouts: [*mut SetLayout; 8],
    compat: [u64; 8],
}
#[repr(C)]
struct DescriptorSet {
    layout: *mut SetLayout,
    pool: Handle,
    prev: Ds,
    next: Ds,
    data: Handle,
    generation: u64,
}
#[repr(C)]
struct Push {
    next: *mut Push,
    set: DescriptorSet,
}
#[derive(Default, Clone, Copy)]
#[repr(C)]
pub(crate) struct Recorded {
    compat: u64,
    pushed: Ds,
}
#[repr(C)]
struct Pool {
    first: Cb,
}
#[repr(C)]
pub(crate) struct CommandBuffer {
    loader: Handle,
    pool: *mut Pool,
    prev: Cb,
    next: Cb,
    buf: *mut u8,
    len: usize,
    cap: usize,
    pushes: *mut Push,
    pub(crate) sets: [[Recorded; 8]; 2],
}
#[repr(C)]
struct AllocateInfo {
    ty: u32,
    next: Input,
    pool: *mut Pool,
    level: u32,
    count: u32,
}

impl CommandBuffer {
    // Metal replay advances by the full padded size, including the two
    // header words. A reset retains the high-water allocation for reuse.
    #[inline]
    unsafe fn record(&mut self, op: u32, bytes: usize) -> Handle {
        unsafe {
            if bytes > u32::MAX as usize - 15 {
                feo_vk_record_oom(bytes);
            }
            let need = (bytes + 15) & !7;
            let end = self.len + need;
            if end > self.cap {
                let Some(cap) = end.max(4096).checked_next_power_of_two() else {
                    feo_vk_record_oom(end);
                };
                let p = realloc(self.buf.cast(), cap);
                if p.is_null() {
                    feo_vk_record_oom(cap);
                }
                self.buf = p.cast();
                self.cap = cap;
            }
            let record = self.buf.add(self.len);
            record.cast::<[u32; 2]>().write([op, need as u32]);
            self.len = end;
            record.add(8).cast()
        }
    }

    #[inline]
    unsafe fn append<T>(&mut self, op: u32) -> *mut T {
        unsafe { self.record(op, size_of::<T>()).cast() }
    }

    unsafe fn reset(&mut self) {
        unsafe {
            while !self.pushes.is_null() {
                let push = self.pushes;
                self.pushes = (*push).next;
                feo_vk_set_release_contents((&raw mut (*push).set).cast());
                free(push.cast());
            }
        }
        self.sets = [[Recorded::default(); 8]; 2];
        self.len = 0;
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_rec(cb: Handle, op: u32, bytes: usize) -> Handle {
    unsafe { (*cb.cast::<CommandBuffer>()).record(op, bytes) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCreateCommandPool(_: Handle, _: Input, _: Input, out: *mut Handle) -> i32 {
    unsafe { out.write(feo_vk_record_alloc(size_of::<Pool>())) }
    0
}

unsafe fn dispose(cb: Cb) {
    unsafe {
        (*cb).reset();
        free((*cb).buf.cast());
        free(cb.cast());
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkDestroyCommandPool(_: Handle, pool: *mut Pool, _: Input) {
    unsafe {
        if pool.is_null() {
            return;
        }
        let mut cb = (*pool).first;
        while !cb.is_null() {
            let next = (*cb).next;
            dispose(cb);
            cb = next;
        }
        free(pool.cast());
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkResetCommandPool(_: Handle, pool: *mut Pool, _: u32) -> i32 {
    unsafe {
        let mut cb = (*pool).first;
        while !cb.is_null() {
            (*cb).reset();
            cb = (*cb).next;
        }
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkAllocateCommandBuffers(
    _: Handle,
    info: *const AllocateInfo,
    out: *mut Cb,
) -> i32 {
    unsafe {
        let pool = (*info).pool;
        for i in 0..(*info).count as usize {
            let cb = feo_vk_record_alloc(size_of::<CommandBuffer>()).cast::<CommandBuffer>();
            (*cb).pool = pool;
            (*cb).next = (*pool).first;
            if let Some(next) = (*cb).next.as_mut() {
                next.prev = cb;
            }
            (*pool).first = cb;
            out.add(i).write(cb);
        }
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkFreeCommandBuffers(_: Handle, _: Handle, count: u32, handles: *const Cb) {
    unsafe {
        for i in 0..count as usize {
            let cb = *handles.add(i);
            if cb.is_null() {
                continue;
            }
            if let Some(prev) = (*cb).prev.as_mut() {
                prev.next = (*cb).next;
            } else {
                (*(*cb).pool).first = (*cb).next;
            }
            if let Some(next) = (*cb).next.as_mut() {
                next.prev = (*cb).prev;
            }
            dispose(cb);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkBeginCommandBuffer(cb: Cb, _: Input) -> i32 {
    unsafe { (*cb).reset() }
    0
}
#[unsafe(no_mangle)]
extern "C" fn h_vkEndCommandBuffer(_: Cb) -> i32 {
    0
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkResetCommandBuffer(cb: Cb, _: u32) -> i32 {
    unsafe { (*cb).reset() }
    0
}

#[repr(C)]
struct BeginInfo {
    ty: u32,
    next: Input,
    pass: Handle,
    framebuffer: Handle,
    area: Rect,
    count: u32,
    clear: *const Clear,
}
#[repr(C)]
struct Begin {
    pass: Handle,
    framebuffer: Handle,
    area: Rect,
    count: u32,
    clear: [Clear; 0],
}
#[repr(C)]
struct AttachmentInfo {
    ty: u32,
    next: Input,
    view: Handle,
    // With no view all later fields may be ignored. The resolve view is
    // also ignored for VK_RESOLVE_MODE_NONE. Preserve those bytes opaquely.
    layout: MaybeUninit<u32>,
    mode: MaybeUninit<u32>,
    resolve: MaybeUninit<Handle>,
    resolve_layout: MaybeUninit<u32>,
    load: MaybeUninit<u32>,
    store: MaybeUninit<u32>,
    clear: Clear,
}
#[repr(C)]
struct RenderInfo {
    ty: u32,
    next: Input,
    flags: u32,
    area: Rect,
    layers: u32,
    mask: u32,
    count: u32,
    colors: *const AttachmentInfo,
    depth: *const AttachmentInfo,
    stencil: *const AttachmentInfo,
}
#[repr(C)]
struct RenderAttachment {
    view: Handle,
    resolve: MaybeUninit<Handle>,
    mode: MaybeUninit<u32>,
    load: MaybeUninit<u32>,
    store: MaybeUninit<u32>,
    clear: Clear,
}
#[repr(C)]
struct Rendering {
    flags: u32,
    area: Rect,
    layers: u32,
    n_colors: u32,
    has_depth: i32,
    has_stencil: i32,
    colors: [RenderAttachment; 8],
    depth: RenderAttachment,
    stencil: RenderAttachment,
}
impl RenderAttachment {
    fn set(&mut self, a: &AttachmentInfo) {
        self.view = a.view;
        self.resolve = a.resolve;
        self.mode = a.mode;
        self.load = a.load;
        self.store = a.store;
        self.clear = a.clear;
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdBeginRenderPass(cb: Cb, info: *const BeginInfo, _: u32) {
    unsafe {
        let info = &*info;
        let count = info.count.min(16);
        let c = (*cb)
            .record(1, size_of::<Begin>() + count as usize * size_of::<Clear>())
            .cast::<Begin>();
        (*c).pass = info.pass;
        (*c).framebuffer = info.framebuffer;
        (*c).area = info.area;
        (*c).count = count;
        if count != 0 {
            let clear = c.byte_add(offset_of!(Begin, clear)).cast::<Clear>();
            ptr::copy_nonoverlapping(info.clear, clear, count as usize);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdBeginRendering(cb: Cb, info: *const RenderInfo) {
    unsafe {
        let info = &*info;
        if info.mask != 0 {
            feo_vk_record_diagnostic(4, info.mask, 0);
        }
        if info.count > 8 {
            feo_vk_record_diagnostic(5, info.count, 0);
        }
        let c = (*cb).append::<Rendering>(2);
        c.write_bytes(0, 1);
        let c = &mut *c;
        c.flags = info.flags;
        c.area = info.area;
        c.layers = info.layers.max(1);
        c.n_colors = info.count.min(8);
        if !info.colors.is_null() {
            for i in 0..c.n_colors as usize {
                c.colors[i].set(&*info.colors.add(i));
            }
        }
        if let Some(depth) = info.depth.as_ref().filter(|a| !a.view.is_null()) {
            c.has_depth = 1;
            c.depth.set(depth);
        }
        if let Some(stencil) = info.stencil.as_ref().filter(|a| !a.view.is_null()) {
            c.has_stencil = 1;
            c.stencil.set(stencil);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdEndRenderPass(cb: Cb) {
    unsafe {
        (*cb).record(3, 0);
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdEndRendering(cb: Cb) {
    unsafe { h_vkCmdEndRenderPass(cb) }
}

#[repr(C)]
struct Pipeline {
    pipeline: Handle,
    compute: u32,
}
#[repr(C)]
struct BindSets {
    first: u32,
    count: u32,
    n_dynamic: u32,
    compute: u32,
    sets: [Ds; 8],
    compat: [u64; 8],
}

fn supported(point: u32) -> bool {
    if point <= 1 {
        return true;
    }
    unsafe { feo_vk_record_diagnostic(6, point, 0) }
    false
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdBindPipeline(cb: Cb, point: u32, pipeline: Handle) {
    if supported(point) {
        unsafe {
            let c = (*cb).append::<Pipeline>(4);
            (*c).pipeline = pipeline;
            (*c).compute = point;
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdBindDescriptorSets(
    cb: Cb,
    point: u32,
    layout: *const PipelineLayout,
    first: u32,
    count: u32,
    sets: *const Ds,
    n_dynamic: u32,
    dynamic: *const u32,
) {
    if !supported(point) || count == 0 || first >= 8 {
        return;
    }
    unsafe {
        let count = count.min(8 - first);
        let bytes = size_of::<BindSets>() + n_dynamic as usize * size_of::<u32>();
        let c = (*cb).record(5, bytes).cast::<BindSets>();
        (*c).first = first;
        (*c).count = count;
        (*c).n_dynamic = n_dynamic;
        (*c).compute = point;
        ptr::copy_nonoverlapping(sets, (&raw mut (*c).sets).cast(), count as usize);
        if n_dynamic != 0 {
            ptr::copy_nonoverlapping(dynamic, c.add(1).cast(), n_dynamic as usize);
        }
        (*c).compat = layout.as_ref().map_or([0; 8], |l| l.compat);

        // An incompatible prefix invalidates earlier pushed descriptors. A
        // change inside the bound range can invalidate all later sets, too.
        let saved = &mut (*cb).sets[point as usize];
        let keys = &(*c).compat;
        let first = first as usize;
        for (slot, &compat) in saved[..first].iter_mut().zip(keys) {
            if slot.compat != compat {
                *slot = Recorded {
                    compat,
                    pushed: null_mut(),
                };
            }
        }
        for i in first..first + count as usize {
            if saved[i].compat != 0 && saved[i].compat != keys[i] {
                for j in i + 1..8 {
                    saved[j] = Recorded {
                        compat: keys[j],
                        pushed: null_mut(),
                    };
                }
            }
            let ds = *sets.add(i - first);
            let pushed = if !ds.is_null() && (*ds).pool.is_null() {
                ds
            } else {
                null_mut()
            };
            saved[i] = Recorded {
                compat: keys[i],
                pushed,
            };
        }
    }
}

unsafe fn push_set(cb: Cb, point: u32, layout: *const PipelineLayout, index: u32) -> Ds {
    unsafe {
        if !supported(point) || layout.is_null() || index >= (*layout).count || index >= 8 {
            return null_mut();
        }
        let i = index as usize;
        let set_layout = (*layout).layouts[i];
        if set_layout.is_null() || (*set_layout).flags & 1 == 0 {
            feo_vk_record_diagnostic(7, index, 0);
            return null_mut();
        }
        // Each push is independent of later writes and lives until reset.
        let push = feo_vk_record_alloc(size_of::<Push>()).cast::<Push>();
        let ds = &raw mut (*push).set;
        (*set_layout).refs.fetch_add(1, Ordering::SeqCst);
        (*ds).layout = set_layout;
        let n = (*set_layout).total;
        (*ds).data = feo_vk_record_alloc(n.max(1) as usize * 32);
        (*ds).generation = feo_vk_next_set_gen();
        let previous = (*cb).sets[point as usize][i];
        if !previous.pushed.is_null() && previous.compat == (*layout).compat[i] {
            feo_vk_record_snapshot((*ds).data, (*previous.pushed).data, n);
        }
        (*push).next = (*cb).pushes;
        (*cb).pushes = push;
        h_vkCmdBindDescriptorSets(cb, point, layout, index, 1, &ds, 0, null());
        ds
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdPushDescriptorSetKHR(
    cb: Cb,
    point: u32,
    layout: *const PipelineLayout,
    index: u32,
    n: u32,
    writes: *const [u64; 8],
) {
    unsafe {
        let ds = push_set(cb, point, layout, index);
        if !ds.is_null() {
            for i in 0..n as usize {
                feo_vk_write_descriptors(ds.cast(), writes.add(i).cast());
            }
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdPushDescriptorSetWithTemplateKHR(
    cb: Cb,
    template: Handle,
    layout: *const PipelineLayout,
    index: u32,
    data: Input,
) {
    unsafe {
        let point = *template.cast::<u32>().add(1);
        let ds = push_set(cb, point, layout, index);
        if !ds.is_null() {
            feo_vk_write_template(ds.cast(), template, data);
        }
    }
}

#[repr(C)]
struct VertexBuffers {
    first: u32,
    count: u32,
    buffers: [Handle; 14],
    offsets: [u64; 14],
    strides: [u64; 14],
    mask: u32,
}
#[repr(C)]
struct IndexBuffer {
    buffer: Handle,
    offset: u64,
    ty: u32,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdBindVertexBuffers(
    cb: Cb,
    first: u32,
    count: u32,
    buffers: *const Handle,
    offsets: *const u64,
) {
    unsafe { h_vkCmdBindVertexBuffers2EXT(cb, first, count, buffers, offsets, null(), null()) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdBindVertexBuffers2EXT(
    cb: Cb,
    first: u32,
    count: u32,
    buffers: *const Handle,
    offsets: *const u64,
    _sizes: *const u64,
    strides: *const u64,
) {
    if count == 0 || first >= 14 {
        return;
    }
    unsafe {
        // Metal's vertex binding method accepts a stride but no size.
        let n = count.min(14 - first) as usize;
        let c = (*cb).append::<VertexBuffers>(6);
        (*c).first = first;
        (*c).count = n as u32;
        ptr::copy_nonoverlapping(buffers, (&raw mut (*c).buffers).cast(), n);
        ptr::copy_nonoverlapping(offsets, (&raw mut (*c).offsets).cast(), n);
        (*c).strides = [0; 14];
        (*c).mask = 0;
        if !strides.is_null() {
            ptr::copy_nonoverlapping(strides, (&raw mut (*c).strides).cast(), n);
            (*c).mask = (1 << n) - 1;
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdBindIndexBuffer(cb: Cb, buffer: Handle, offset: u64, ty: u32) {
    unsafe {
        let c = (*cb).append::<IndexBuffer>(7);
        (*c).buffer = buffer;
        (*c).offset = offset;
        (*c).ty = ty;
    }
}

unsafe fn record_array<T>(cb: Cb, op: u32, first: u32, count: u32, entries: *const T) {
    if count == 0 || entries.is_null() || count > MAX_VIEWPORTS.saturating_sub(first) {
        return;
    }
    unsafe {
        let c = (*cb)
            .record(op, 8 + count as usize * size_of::<T>())
            .cast::<[u32; 2]>();
        c.write([first, count]);
        ptr::copy_nonoverlapping(entries, c.add(1).cast(), count as usize);
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdSetViewport(cb: Cb, first: u32, count: u32, entries: *const [f32; 6]) {
    unsafe { record_array(cb, 8, first, count, entries) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdSetScissor(cb: Cb, first: u32, count: u32, entries: *const Rect) {
    unsafe { record_array(cb, 9, first, count, entries) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdSetViewportWithCountEXT(cb: Cb, count: u32, entries: *const [f32; 6]) {
    unsafe { record_array(cb, 35, 0, count.min(MAX_VIEWPORTS), entries) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdSetScissorWithCountEXT(cb: Cb, count: u32, entries: *const Rect) {
    unsafe { record_array(cb, 36, 0, count.min(MAX_VIEWPORTS), entries) }
}

unsafe fn dynamic_state(cb: Cb, values: [u32; 6]) {
    unsafe { (*cb).append::<[u32; 6]>(37).write(values) }
}
macro_rules! dynamic {
    ($name:ident, $bit:expr, $flag:expr) => {
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $name(cb: Cb, value: u32) {
            let value = if $flag { u32::from(value != 0) } else { value };
            unsafe { dynamic_state(cb, [1 << $bit, value, 0, 0, 0, 0]) }
        }
    };
}
dynamic!(h_vkCmdSetCullModeEXT, 0, false);
dynamic!(h_vkCmdSetFrontFaceEXT, 1, false);
dynamic!(h_vkCmdSetDepthTestEnableEXT, 6, true);
dynamic!(h_vkCmdSetDepthWriteEnableEXT, 7, true);
dynamic!(h_vkCmdSetDepthCompareOpEXT, 8, false);
dynamic!(h_vkCmdSetDepthBoundsTestEnableEXT, 9, true);
dynamic!(h_vkCmdSetStencilTestEnableEXT, 10, true);

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdSetPrimitiveTopologyEXT(cb: Cb, topology: u32) {
    unsafe {
        if topology == 5 {
            feo_vk_record_fan();
        }
        dynamic_state(cb, [1 << 2, topology, 0, 0, 0, 0]);
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdSetStencilOpEXT(
    cb: Cb,
    faces: u32,
    fail: u32,
    pass: u32,
    depth_fail: u32,
    compare: u32,
) {
    unsafe { dynamic_state(cb, [1 << 11, faces, fail, pass, depth_fail, compare]) }
}

const _: () = {
    assert!(size_of::<CommandBuffer>() == 320 && offset_of!(CommandBuffer, sets) == 64);
    assert!(size_of::<Push>() == 56 && size_of::<PipelineLayout>() == 136);
    assert!(size_of::<RenderPass>() == 396 && size_of::<Framebuffer>() == 144);
    assert!(size_of::<Begin>() == 40 && offset_of!(Begin, clear) == 36);
    assert!(size_of::<Rendering>() == 520 && offset_of!(Rendering, colors) == 40);
    assert!(size_of::<BindSets>() == 144 && size_of::<Pipeline>() == 16);
    assert!(size_of::<VertexBuffers>() == 352 && size_of::<IndexBuffer>() == 24);
    assert!(size_of::<RenderInfo>() == 72 && size_of::<AttachmentInfo>() == 72);
    assert!(size_of::<BeginInfo>() == 64 && size_of::<AllocateInfo>() == 32);
};
