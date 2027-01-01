// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Vulkan command recording and event state. The replay engine reads the
//! command stream as C records. The installer checks the opcodes and ABI.
//!
//! Safety for all Vulkan entry points follows the Vulkan host contract.
//! The command buffer is exclusive, handles stay live, and any counted
//! input spans are readable and disjoint from the recording arena. No
//! pointer into that arena survives a subsequent reservation.

use std::{
    ffi::c_void,
    mem::{MaybeUninit, offset_of},
    ptr,
    sync::atomic::{AtomicU64, Ordering},
};

type Handle = *mut c_void;
type Input = *const c_void;

#[repr(u32)]
enum Diagnostic {
    DispatchBase,
    DeviceMask,
    UpdateBuffer,
    BlitImage,
    ResolveImage,
    NextSubpass,
    QueryCopy,
    PushConstants,
}

unsafe extern "C" {
    fn feo_vk_rec(cb: Handle, op: u32, size: usize) -> Handle;
    fn feo_vk_record_alloc(size: usize) -> Handle;
    fn feo_vk_cmd_done() -> u64;
    fn feo_vk_cmd_forget_sets(cb: Handle);
    fn feo_vk_cmd_diagnostic(kind: Diagnostic, a: u32, b: u32, c: u32);
    fn free(p: Handle);
}

#[derive(Clone, Copy)]
#[repr(u32)]
enum Op {
    DrawIndexed = 10,
    CopyBuffer,
    BufferToImage,
    Draw,
    Push,
    CopyImage,
    ImageToBuffer,
    QueryReset,
    Timestamp,
    QueryBegin,
    QueryEnd,
    ClearImage,
    Stencil,
    Dispatch,
    Dynamic,
    DrawIndirect,
    Fill,
    Update,
    Resolve,
    Blit,
    Event,
    Execute,
    QueryCopy,
    ClearAttachments,
    Barrier,
}

// The shared allocator returns eight-byte aligned, uninitialized payloads.
// Reserve sizeof(header) even when a flexible member starts in tail padding.
#[inline]
unsafe fn reserve<T>(cb: Handle, op: Op, header: T, extra: usize) -> *mut T {
    const {
        assert!(align_of::<T>() <= 8);
    }
    unsafe {
        let dst = feo_vk_rec(cb, op as u32, size_of::<T>() + extra).cast::<T>();
        dst.write(header);
        dst
    }
}

#[inline]
unsafe fn record<T>(cb: Handle, op: Op, header: T) {
    unsafe {
        reserve(cb, op, header, 0);
    }
}

#[inline]
unsafe fn append<T>(dst: *mut T, src: *const T, n: u32) {
    if n != 0 {
        unsafe { ptr::copy_nonoverlapping(src, dst, n as usize) };
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdDraw(cb: Handle, count: u32, instances: u32, first: u32, base: u32) {
    unsafe { record(cb, Op::Draw, [count, instances, first, base]) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdDrawIndexed(
    cb: Handle,
    count: u32,
    instances: u32,
    first: u32,
    offset: i32,
    base: u32,
) {
    unsafe {
        record(
            cb,
            Op::DrawIndexed,
            [count, instances, first, offset as u32, base],
        )
    }
}

#[repr(C)]
pub(crate) struct Indirect {
    pub(crate) buffer: Handle,
    pub(crate) offset: u64,
    pub(crate) count: u32,
    pub(crate) stride: u32,
    pub(crate) indexed: i32,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdDrawIndirect(
    cb: Handle,
    buffer: Handle,
    offset: u64,
    count: u32,
    stride: u32,
) {
    unsafe {
        record(
            cb,
            Op::DrawIndirect,
            Indirect {
                buffer,
                offset,
                count,
                stride,
                indexed: 0,
            },
        )
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdDrawIndexedIndirect(
    cb: Handle,
    buffer: Handle,
    offset: u64,
    count: u32,
    stride: u32,
) {
    unsafe {
        record(
            cb,
            Op::DrawIndirect,
            Indirect {
                buffer,
                offset,
                count,
                stride,
                indexed: 1,
            },
        )
    }
}

#[repr(C)]
pub(crate) struct Dispatch {
    pub(crate) groups: [u32; 3],
    pub(crate) buffer: Handle,
    pub(crate) offset: u64,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdDispatch(cb: Handle, x: u32, y: u32, z: u32) {
    unsafe {
        record(
            cb,
            Op::Dispatch,
            Dispatch {
                groups: [x, y, z],
                buffer: ptr::null_mut(),
                offset: 0,
            },
        )
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdDispatchIndirect(cb: Handle, buffer: Handle, offset: u64) {
    unsafe {
        record(
            cb,
            Op::Dispatch,
            Dispatch {
                groups: [0; 3],
                buffer,
                offset,
            },
        )
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdDispatchBase(
    cb: Handle,
    bx: u32,
    by: u32,
    bz: u32,
    x: u32,
    y: u32,
    z: u32,
) {
    // Metal cannot represent nonzero base workgroup coordinates.
    if bx | by | bz != 0 {
        unsafe { feo_vk_cmd_diagnostic(Diagnostic::DispatchBase, bx, by, bz) };
    } else {
        unsafe { h_vkCmdDispatch(cb, x, y, z) };
    }
}

#[repr(C)]
struct Dynamic {
    what: i32,
    values: [f32; 4],
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdSetBlendConstants(cb: Handle, values: *const [f32; 4]) {
    unsafe {
        record(
            cb,
            Op::Dynamic,
            Dynamic {
                what: 0,
                values: *values,
            },
        )
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdSetDepthBias(cb: Handle, bias: f32, clamp: f32, slope: f32) {
    unsafe {
        record(
            cb,
            Op::Dynamic,
            Dynamic {
                what: 1,
                values: [bias, clamp, slope, 0.],
            },
        )
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdSetDepthBounds(cb: Handle, low: f32, high: f32) {
    unsafe {
        record(
            cb,
            Op::Dynamic,
            Dynamic {
                what: 2,
                values: [low, high, 0., 0.],
            },
        )
    }
}

#[unsafe(no_mangle)]
extern "C" fn h_vkCmdSetLineWidth(_: Handle, _: f32) {
    // wideLines is disabled. Metal always draws single-pixel lines.
}

#[unsafe(no_mangle)]
extern "C" fn h_vkCmdSetDeviceMask(_: Handle, mask: u32) {
    if mask != 1 {
        unsafe { feo_vk_cmd_diagnostic(Diagnostic::DeviceMask, mask, 0, 0) };
    }
}

#[unsafe(no_mangle)]
extern "C" fn h_vkCmdNextSubpass(_: Handle, _: u32) {
    unsafe { feo_vk_cmd_diagnostic(Diagnostic::NextSubpass, 0, 0, 0) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdSetStencilCompareMask(cb: Handle, faces: u32, value: u32) {
    unsafe { record(cb, Op::Stencil, [0, faces, value]) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdSetStencilWriteMask(cb: Handle, faces: u32, value: u32) {
    unsafe { record(cb, Op::Stencil, [1, faces, value]) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdSetStencilReference(cb: Handle, faces: u32, value: u32) {
    unsafe { record(cb, Op::Stencil, [2, faces, value]) }
}

#[repr(C)]
pub(crate) struct Fill {
    pub(crate) dst: Handle,
    pub(crate) offset: u64,
    pub(crate) size: u64,
    pub(crate) data: u32,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdFillBuffer(cb: Handle, dst: Handle, offset: u64, size: u64, data: u32) {
    unsafe {
        record(
            cb,
            Op::Fill,
            Fill {
                dst,
                offset,
                size,
                data,
            },
        )
    }
}

// Prefixes of the private host resources. Only read immutable metadata.
#[repr(C)]
struct Buffer {
    size: u64,
    usage: u32,
}

#[repr(C)]
struct Image {
    texture: Handle,
    description: Handle,
    format: u32,
    kind: u32,
    extent: [u32; 3],
    mips: u32,
    layers: u32,
    samples: u32,
    size: u64,
    serial: u64,
    usage: u32,
}

const TRANSFER_SRC: u32 = 1;
const TRANSFER_DST: u32 = 2;

#[repr(C)]
pub(crate) struct Update {
    pub(crate) dst: Handle,
    pub(crate) offset: u64,
    pub(crate) len: u32,
    pub(crate) data: [u8; 0],
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdUpdateBuffer(
    cb: Handle,
    dst: Handle,
    offset: u64,
    size: u64,
    data: *const u8,
) {
    let buffer = dst.cast::<Buffer>();
    let (usage, capacity) = unsafe { ((*buffer).usage, (*buffer).size) };
    if usage & TRANSFER_DST == 0
        || !(1..=65536).contains(&size)
        || (offset | size) & 3 != 0
        || offset > capacity
        || size > capacity - offset
    {
        unsafe { feo_vk_cmd_diagnostic(Diagnostic::UpdateBuffer, 0, 0, 0) };
        return;
    }
    unsafe {
        let header = Update {
            dst,
            offset,
            len: size as u32,
            data: [],
        };
        let cmd = reserve(cb, Op::Update, header, size as usize);
        append((&raw mut (*cmd).data).cast(), data, size as u32);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdPushConstants(
    cb: Handle,
    _: Handle,
    stages: u32,
    offset: u32,
    size: u32,
    data: *const u8,
) {
    if offset >= 256 || size > 256 - offset {
        unsafe { feo_vk_cmd_diagnostic(Diagnostic::PushConstants, offset, size, 0) };
        return;
    }
    unsafe {
        let cmd = reserve(cb, Op::Push, [offset, size, stages], size as usize);
        append(cmd.add(1).cast(), data, size);
    }
}

// Vulkan 1.3 copy regions add sType and pNext to the original record.
// Copy the original bytes directly into the arena, skipping both the
// extension header and trailing alignment padding of each source record.
type BufferCopy = [u64; 3];
type BufferImageCopy = [u64; 7];
type ImageCopy = [u32; 17];
type ImageBlit = [u32; 20];

#[repr(C)]
struct Extension {
    kind: u32,
    next: Input,
}

#[repr(C)]
struct Region2<T> {
    extension: Extension,
    region: T,
}

#[repr(C)]
pub(crate) struct Transfer<T> {
    pub(crate) src: Handle,
    pub(crate) dst: Handle,
    pub(crate) count: u32,
    pub(crate) regions: [T; 0],
}

#[repr(C)]
struct Blit {
    src: Handle,
    dst: Handle,
    filter: u32,
    count: u32,
}

const _: () = {
    assert!(offset_of!(Transfer<ImageCopy>, regions) == 20);
    assert!(offset_of!(Transfer<BufferCopy>, regions) == 24);
    assert!(offset_of!(Update, data) == 20);
    assert!(offset_of!(Image, usage) == 64);
};

enum Regions<T> {
    Plain(*const T),
    Extended(*const Region2<T>),
}

impl<T> Regions<T> {
    unsafe fn write(self, out: *mut T, count: u32) {
        unsafe {
            match self {
                Self::Plain(src) => append(out, src, count),
                Self::Extended(src) => {
                    for i in 0..count as usize {
                        ptr::copy_nonoverlapping(&raw const (*src.add(i)).region, out.add(i), 1);
                    }
                }
            }
        }
    }
}

unsafe fn transfer<T>(
    cb: Handle,
    op: Op,
    src: Handle,
    dst: Handle,
    count: u32,
    regions: Regions<T>,
) {
    let header = Transfer::<T> {
        src,
        dst,
        count,
        regions: [],
    };
    unsafe {
        let cmd = reserve(cb, op, header, count as usize * size_of::<T>());
        regions.write((&raw mut (*cmd).regions).cast(), count);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdCopyBuffer(
    cb: Handle,
    src: Handle,
    dst: Handle,
    n: u32,
    r: *const BufferCopy,
) {
    unsafe { transfer(cb, Op::CopyBuffer, src, dst, n, Regions::Plain(r)) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdCopyBufferToImage(
    cb: Handle,
    src: Handle,
    dst: Handle,
    _: u32,
    n: u32,
    r: *const BufferImageCopy,
) {
    unsafe { transfer(cb, Op::BufferToImage, src, dst, n, Regions::Plain(r)) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdCopyImageToBuffer(
    cb: Handle,
    src: Handle,
    _: u32,
    dst: Handle,
    n: u32,
    r: *const BufferImageCopy,
) {
    unsafe { transfer(cb, Op::ImageToBuffer, src, dst, n, Regions::Plain(r)) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdCopyImage(
    cb: Handle,
    src: Handle,
    _: u32,
    dst: Handle,
    _: u32,
    n: u32,
    r: *const ImageCopy,
) {
    unsafe { transfer(cb, Op::CopyImage, src, dst, n, Regions::Plain(r)) }
}

#[repr(C)]
struct Images {
    src: Handle,
    src_layout: u32,
    dst: Handle,
    dst_layout: u32,
}

impl Images {
    unsafe fn valid(&self, filter: Option<u32>) -> bool {
        const GENERAL: u32 = 1;
        const SOURCE: u32 = 6;
        const DESTINATION: u32 = 7;
        const SHARED_PRESENT: u32 = 1_000_111_000;
        let src = self.src.cast::<Image>();
        let dst = self.dst.cast::<Image>();
        unsafe {
            (*src).usage & TRANSFER_SRC != 0
                && (*dst).usage & TRANSFER_DST != 0
                && matches!(self.src_layout, GENERAL | SOURCE | SHARED_PRESENT)
                && matches!(self.dst_layout, GENERAL | DESTINATION | SHARED_PRESENT)
                && (*dst).samples == 1
                && match filter {
                    Some(f) => (*src).samples == 1 && f <= 1,
                    None => (*src).format == (*dst).format && (*src).samples > 1,
                }
        }
    }

    unsafe fn blit(&self, cb: Handle, count: u32, regions: Regions<ImageBlit>, filter: u32) {
        unsafe {
            if !self.valid(Some(filter)) {
                feo_vk_cmd_diagnostic(Diagnostic::BlitImage, 0, 0, 0);
                return;
            }
            let header = Blit {
                src: self.src,
                dst: self.dst,
                filter,
                count,
            };
            let cmd = reserve(
                cb,
                Op::Blit,
                header,
                count as usize * size_of::<ImageBlit>(),
            );
            regions.write(cmd.add(1).cast(), count);
        }
    }

    unsafe fn resolve(&self, cb: Handle, count: u32, regions: Regions<ImageCopy>) {
        unsafe {
            if !self.valid(None) {
                feo_vk_cmd_diagnostic(Diagnostic::ResolveImage, 0, 0, 0);
                return;
            }
            transfer(cb, Op::Resolve, self.src, self.dst, count, regions);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdBlitImage(
    cb: Handle,
    src: Handle,
    src_layout: u32,
    dst: Handle,
    dst_layout: u32,
    n: u32,
    r: *const ImageBlit,
    filter: u32,
) {
    unsafe {
        Images {
            src,
            src_layout,
            dst,
            dst_layout,
        }
        .blit(cb, n, Regions::Plain(r), filter)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdResolveImage(
    cb: Handle,
    src: Handle,
    src_layout: u32,
    dst: Handle,
    dst_layout: u32,
    n: u32,
    r: *const ImageCopy,
) {
    unsafe {
        Images {
            src,
            src_layout,
            dst,
            dst_layout,
        }
        .resolve(cb, n, Regions::Plain(r))
    }
}

#[repr(C)]
struct CopyInfo<T> {
    extension: Extension,
    src: Handle,
    dst: Handle,
    count: u32,
    regions: *const Region2<T>,
}

#[repr(C)]
struct ToImageInfo {
    extension: Extension,
    src: Handle,
    dst: Handle,
    layout: u32,
    count: u32,
    regions: *const Region2<BufferImageCopy>,
}

#[repr(C)]
struct FromImageInfo {
    extension: Extension,
    src: Handle,
    layout: u32,
    dst: Handle,
    count: u32,
    regions: *const Region2<BufferImageCopy>,
}

#[repr(C)]
struct ImageInfo<T> {
    extension: Extension,
    src: Handle,
    src_layout: u32,
    dst: Handle,
    dst_layout: u32,
    count: u32,
    regions: *const Region2<T>,
}

impl<T> ImageInfo<T> {
    fn images(&self) -> Images {
        Images {
            src: self.src,
            src_layout: self.src_layout,
            dst: self.dst,
            dst_layout: self.dst_layout,
        }
    }
}

#[repr(C)]
struct BlitInfo {
    info: ImageInfo<ImageBlit>,
    filter: u32,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdCopyBuffer2(cb: Handle, ci: *const CopyInfo<BufferCopy>) {
    unsafe {
        let ci = &*ci;
        transfer(
            cb,
            Op::CopyBuffer,
            ci.src,
            ci.dst,
            ci.count,
            Regions::Extended(ci.regions),
        );
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdCopyBufferToImage2(cb: Handle, ci: *const ToImageInfo) {
    unsafe {
        let ci = &*ci;
        transfer(
            cb,
            Op::BufferToImage,
            ci.src,
            ci.dst,
            ci.count,
            Regions::Extended(ci.regions),
        );
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdCopyImageToBuffer2(cb: Handle, ci: *const FromImageInfo) {
    unsafe {
        let ci = &*ci;
        transfer(
            cb,
            Op::ImageToBuffer,
            ci.src,
            ci.dst,
            ci.count,
            Regions::Extended(ci.regions),
        );
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdCopyImage2(cb: Handle, ci: *const ImageInfo<ImageCopy>) {
    unsafe {
        let ci = &*ci;
        transfer(
            cb,
            Op::CopyImage,
            ci.src,
            ci.dst,
            ci.count,
            Regions::Extended(ci.regions),
        );
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdBlitImage2(cb: Handle, ci: *const BlitInfo) {
    unsafe {
        let ci = &*ci;
        let info = &ci.info;
        info.images()
            .blit(cb, info.count, Regions::Extended(info.regions), ci.filter);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdResolveImage2(cb: Handle, ci: *const ImageInfo<ImageCopy>) {
    unsafe {
        let ci = &*ci;
        ci.images()
            .resolve(cb, ci.count, Regions::Extended(ci.regions));
    }
}

type Attachment = [u32; 6];
type ClearRect = [u32; 6];
type SubresourceRange = [u32; 5];

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdClearAttachments(
    cb: Handle,
    n: u32,
    attachments: *const Attachment,
    nr: u32,
    rects: *const ClearRect,
) {
    let extra = n as usize * size_of::<Attachment>() + nr as usize * size_of::<ClearRect>();
    unsafe {
        let cmd = reserve(cb, Op::ClearAttachments, [n, nr], extra);
        let out = cmd.add(1).cast::<Attachment>();
        append(out, attachments, n);
        append(out.add(n as usize).cast(), rects, nr);
    }
}

// The caller may leave inactive union members or unused aspects
// uninitialized. Replay interprets the value according to the format.
#[repr(C)]
union ClearValue {
    color: MaybeUninit<[u32; 4]>,
    depth_stencil: MaybeUninit<[u32; 2]>,
}

#[repr(C)]
struct ClearImage {
    image: Handle,
    depth_stencil: i32,
    value: ClearValue,
    count: u32,
}

unsafe fn clear_image(cb: Handle, header: ClearImage, ranges: *const SubresourceRange) {
    let count = header.count;
    unsafe {
        let cmd = reserve(
            cb,
            Op::ClearImage,
            header,
            count as usize * size_of::<SubresourceRange>(),
        );
        append(cmd.add(1).cast(), ranges, count);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdClearColorImage(
    cb: Handle,
    image: Handle,
    _: u32,
    color: *const MaybeUninit<[u32; 4]>,
    count: u32,
    ranges: *const SubresourceRange,
) {
    unsafe {
        clear_image(
            cb,
            ClearImage {
                image,
                depth_stencil: 0,
                value: ClearValue { color: *color },
                count,
            },
            ranges,
        )
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdClearDepthStencilImage(
    cb: Handle,
    image: Handle,
    _: u32,
    values: *const MaybeUninit<[u32; 2]>,
    count: u32,
    ranges: *const SubresourceRange,
) {
    unsafe {
        clear_image(
            cb,
            ClearImage {
                image,
                depth_stencil: 1,
                value: ClearValue {
                    depth_stencil: *values,
                },
                count,
            },
            ranges,
        );
    }
}

#[repr(C)]
struct Secondary {
    count: u32,
    commands: [Handle; 0],
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdExecuteCommands(cb: Handle, count: u32, commands: *const Handle) {
    unsafe {
        let cmd = reserve(
            cb,
            Op::Execute,
            Secondary {
                count,
                commands: [],
            },
            count as usize * size_of::<Handle>(),
        );
        append((&raw mut (*cmd).commands).cast(), commands, count);
        // Secondary command buffers have independent descriptor state.
        feo_vk_cmd_forget_sets(cb);
    }
}

// Event values are submit tickets, except for immediately set (zero)
// and reset (FENCE_NONE). Replay stores tickets using C11 seq_cst atomics.
const FENCE_NONE: u64 = u64::MAX;
type Event = *mut AtomicU64;

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCreateEvent(_: Handle, _: Input, _: Input, out: *mut Event) -> i32 {
    unsafe {
        let event = feo_vk_record_alloc(size_of::<AtomicU64>()).cast::<AtomicU64>();
        event.write(AtomicU64::new(FENCE_NONE));
        out.write(event);
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkDestroyEvent(_: Handle, event: Event, _: Input) {
    unsafe { free(event.cast()) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkGetEventStatus(_: Handle, event: Event) -> i32 {
    let ticket = unsafe { (*event).load(Ordering::SeqCst) };
    if ticket != FENCE_NONE && unsafe { feo_vk_cmd_done() } >= ticket {
        3 // VK_EVENT_SET
    } else {
        4 // VK_EVENT_RESET
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkSetEvent(_: Handle, event: Event) -> i32 {
    unsafe { (*event).store(0, Ordering::SeqCst) };
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkResetEvent(_: Handle, event: Event) -> i32 {
    unsafe { (*event).store(FENCE_NONE, Ordering::SeqCst) };
    0
}

#[repr(C)]
struct EventChange {
    event: Event,
    set: i32,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdSetEvent(cb: Handle, event: Event, _: u32) {
    unsafe { record(cb, Op::Event, EventChange { event, set: 1 }) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdResetEvent(cb: Handle, event: Event, _: u32) {
    unsafe { record(cb, Op::Event, EventChange { event, set: 0 }) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdSetEvent2(cb: Handle, event: Event, _: Input) {
    unsafe { h_vkCmdSetEvent(cb, event, 0) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdResetEvent2(cb: Handle, event: Event, _: u64) {
    unsafe { h_vkCmdResetEvent(cb, event, 0) }
}

// Events set earlier on the single serial queue are already ordered.
// Metal tracks resource hazards between passes and blits.
#[unsafe(no_mangle)]
extern "C" fn h_vkCmdWaitEvents(
    _: Handle,
    _: u32,
    _: Input,
    _: u32,
    _: u32,
    _: u32,
    _: Input,
    _: u32,
    _: Input,
    _: u32,
    _: Input,
) {
}
#[unsafe(no_mangle)]
extern "C" fn h_vkCmdWaitEvents2(_: Handle, _: u32, _: Input, _: Input) {}
#[unsafe(no_mangle)]
extern "C" fn h_vkCmdPipelineBarrier(
    _: Handle,
    _: u32,
    _: u32,
    _: u32,
    _: u32,
    _: Input,
    _: u32,
    _: Input,
    _: u32,
    _: Input,
) {
}

#[repr(C)]
struct Dependency {
    extension: Extension,
    flags: u32,
    memory_count: u32,
    memory: Input,
    buffer_count: u32,
    buffers: Input,
    image_count: u32,
    images: Input,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdPipelineBarrier2(cb: Handle, info: *const Dependency) {
    unsafe {
        // End the active encoder when a dependency is present.
        if (*info).memory_count | (*info).buffer_count | (*info).image_count != 0 {
            feo_vk_rec(cb, Op::Barrier as u32, 0);
        }
    }
}

#[repr(C)]
struct Query {
    pool: Handle,
    first: u32,
    count: u32,
    stage: u32,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdResetQueryPool(cb: Handle, pool: Handle, first: u32, count: u32) {
    unsafe {
        record(
            cb,
            Op::QueryReset,
            Query {
                pool,
                first,
                count,
                stage: 0,
            },
        )
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdWriteTimestamp(cb: Handle, stage: u32, pool: Handle, first: u32) {
    unsafe {
        record(
            cb,
            Op::Timestamp,
            Query {
                pool,
                first,
                count: 1,
                stage,
            },
        )
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdWriteTimestamp2(cb: Handle, stage: u64, pool: Handle, first: u32) {
    const TOP_OF_PIPE: u32 = 1;
    const BOTTOM_OF_PIPE: u32 = 0x2000;
    let stage = if stage <= 1 {
        TOP_OF_PIPE
    } else {
        BOTTOM_OF_PIPE
    };
    unsafe { h_vkCmdWriteTimestamp(cb, stage, pool, first) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdBeginQuery(cb: Handle, pool: Handle, first: u32, _: u32) {
    unsafe {
        record(
            cb,
            Op::QueryBegin,
            Query {
                pool,
                first,
                count: 1,
                stage: 0,
            },
        )
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdEndQuery(cb: Handle, pool: Handle, first: u32) {
    unsafe {
        record(
            cb,
            Op::QueryEnd,
            Query {
                pool,
                first,
                count: 1,
                stage: 0,
            },
        )
    }
}

#[repr(C)]
struct QueryPool {
    kind: u32,
    count: u32,
}

#[repr(C)]
struct QueryCopy {
    pool: Handle,
    first: u32,
    count: u32,
    dst: Handle,
    offset: u64,
    stride: u64,
    flags: u32,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkCmdCopyQueryPoolResults(
    cb: Handle,
    pool: Handle,
    first: u32,
    count: u32,
    dst: Handle,
    offset: u64,
    stride: u64,
    flags: u32,
) {
    if count == 0 {
        return;
    }
    const RESULT_64: u32 = 1;
    const WITH_AVAILABILITY: u32 = 4;
    let word = if flags & RESULT_64 != 0 { 8 } else { 4 };
    let row = if flags & WITH_AVAILABILITY != 0 {
        word * 2
    } else {
        word
    };
    let capacity = unsafe { (*pool.cast::<QueryPool>()).count };
    if first > capacity || count > capacity - first {
        unsafe { feo_vk_cmd_diagnostic(Diagnostic::QueryCopy, 0, 0, 0) };
        return;
    }
    let buffer = dst.cast::<Buffer>();
    let (usage, size) = unsafe { ((*buffer).usage, (*buffer).size) };
    if usage & TRANSFER_DST == 0
        || !offset.is_multiple_of(word)
        || offset > size
        || row > size - offset
        || (count > 1
            && (stride < row
                || !stride.is_multiple_of(word)
                || stride > (size - offset - row) / u64::from(count - 1)))
    {
        unsafe { feo_vk_cmd_diagnostic(Diagnostic::QueryCopy, 0, 0, 0) };
        return;
    }
    unsafe {
        record(
            cb,
            Op::QueryCopy,
            QueryCopy {
                pool,
                first,
                count,
                dst,
                offset,
                stride,
                flags,
            },
        )
    }
}
