// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Vulkan submission for the serial Metal queue. Both APIs borrow the
//! caller's command lists directly, including large vkQueueSubmit2 batches.
//! Queue entry, Metal allocations and replay retain their ARC scope.
//!
//! The caller supplies live Vulkan handles and counted arrays. Internal
//! streams come from the host recorder and remain immutable for the submit.
//! The host holds its queue lock from preflight through execution or commit.

use std::{
    ffi::c_void,
    mem::offset_of,
    ptr,
    sync::atomic::{AtomicU64, Ordering::SeqCst},
};

type Handle = *mut c_void;
type Input = *const c_void;
type Fence = *mut AtomicU64;
type Command = *const CommandBuffer;

unsafe extern "C" {
    fn feo_vk_submit_queue(batch: Input, fence: Fence);
    fn feo_vk_submit_memory(memory: Handle, length: *mut u64, base: *mut Handle) -> i32;
    fn feo_vk_submit_replay(encoder: Handle, queries: Handle, command: Command);
    fn feo_vk_submit_sparse();
}

#[repr(C)]
struct SubmitInfo {
    ty: u32,
    next: Input,
    wait_count: u32,
    waits: Input,
    stages: Input,
    count: u32,
    commands: *const Command,
    signal_count: u32,
    signals: Input,
}

#[repr(C)]
struct SubmitInfo2 {
    ty: u32,
    next: Input,
    flags: u32,
    wait_count: u32,
    waits: Input,
    count: u32,
    commands: *const CommandInfo,
    signal_count: u32,
    signals: Input,
}

#[repr(C)]
struct CommandInfo {
    ty: u32,
    next: Input,
    command: Command,
    mask: u32,
}

enum Batch {
    Basic(*const SubmitInfo, u32),
    Extended(*const SubmitInfo2, u32),
}

impl Batch {
    // Keep primary and secondary order exactly as supplied. This layer
    // exposes one serial queue and does not consume semaphore arrays.
    unsafe fn walk(&self, mut visit: impl FnMut(Command) -> bool) -> bool {
        unsafe {
            match *self {
                Self::Basic(ptr, n) => (0..n as usize).all(|i| {
                    let info = ptr.add(i);
                    (0..(*info).count as usize).all(|j| visit(*(*info).commands.add(j)))
                }),
                Self::Extended(ptr, n) => (0..n as usize).all(|i| {
                    let info = ptr.add(i);
                    (0..(*info).count as usize).all(|j| visit((*(*info).commands.add(j)).command))
                }),
            }
        }
    }

    unsafe fn submit(&self, fence: Fence) -> i32 {
        // The scope callback borrows this batch synchronously. The Metal
        // completion handler retains only its own query write list.
        unsafe { feo_vk_submit_queue(ptr::from_ref(self).cast(), fence) };
        0
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkQueueSubmit(
    _: Handle,
    n: u32,
    ptr: *const SubmitInfo,
    fence: Fence,
) -> i32 {
    unsafe { Batch::Basic(ptr, n).submit(fence) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkQueueSubmit2(
    _: Handle,
    n: u32,
    ptr: *const SubmitInfo2,
    fence: Fence,
) -> i32 {
    unsafe { Batch::Extended(ptr, n).submit(fence) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn h_vkQueueBindSparse(_: Handle, n: u32, _: Input, fence: Fence) -> i32 {
    const FEATURE_NOT_PRESENT: i32 = -8;
    if n != 0 {
        unsafe { feo_vk_submit_sparse() };
    }
    if let Some(value) = unsafe { fence.as_ref() } {
        value.store(0, SeqCst);
    }
    if n == 0 { 0 } else { FEATURE_NOT_PRESENT }
}

// Private command stream ABI, checked alongside vk_cmd in the installer.
const BEGIN_PASS: u32 = 1;
const BEGIN_RENDERING: u32 = 2;
const DRAW_INDEXED: u32 = 10;
const COPY_BUFFER: u32 = 11;
const COPY_TO_IMAGE: u32 = 12;
const DRAW: u32 = 13;
const COPY_IMAGE: u32 = 15;
const COPY_TO_BUFFER: u32 = 16;
const TIMESTAMP: u32 = 18;
const BEGIN_QUERY: u32 = 19;
const END_QUERY: u32 = 20;
const CLEAR_IMAGE: u32 = 21;
const DISPATCH: u32 = 23;
const DRAW_INDIRECT: u32 = 25;
const FILL: u32 = 26;
const UPDATE: u32 = 27;
const RESOLVE: u32 = 28;
const BLIT: u32 = 29;
const EXECUTE: u32 = 31;
const COPY_QUERY: u32 = 32;
const CLEAR_ATTACHMENTS: u32 = 33;
const BARRIER: u32 = 34;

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
struct Header {
    op: u32,
    size: u32,
}

#[repr(C)]
struct Secondary {
    count: u32,
    commands: [Command; 0],
}

// Command bodies contain uninitialized padding, so only inspect typed fields.
// A null secondary is skipped, and a zero-length buffer may own no allocation.
unsafe fn records(cb: Command) -> impl Iterator<Item = (u32, *const u8)> {
    let mut offset = 0;
    let len = if cb.is_null() {
        0
    } else {
        unsafe { (*cb).len }
    };
    std::iter::from_fn(move || {
        if offset >= len {
            return None;
        }
        unsafe {
            let h = (*cb).buf.add(offset).cast::<Header>();
            offset += (*h).size as usize;
            Some(((*h).op, h.add(1).cast()))
        }
    })
}

unsafe fn secondaries(body: *const u8) -> impl Iterator<Item = Command> {
    let exec = body.cast::<Secondary>();
    unsafe {
        let list = (&raw const (*exec).commands).cast::<Command>();
        (0..(*exec).count as usize).map(move |i| *list.add(i))
    }
}

#[repr(C)]
struct Buffer {
    size: u64,
    usage: u32,
    memory: Handle,
    offset: u64,
}

#[repr(C)]
struct CopyBuffer {
    source: *const Buffer,
    destination: *const Buffer,
    count: u32,
    regions: [[u64; 3]; 0],
}

#[repr(C)]
struct Fill {
    destination: *const Buffer,
    offset: u64,
    size: u64,
    data: u32,
}

#[repr(C)]
struct Update {
    destination: *const Buffer,
    offset: u64,
    size: u32,
    data: [u8; 0],
}

const _: () = {
    assert!(size_of::<SubmitInfo>() == 72 && offset_of!(SubmitInfo, commands) == 48);
    assert!(size_of::<SubmitInfo2>() == 64 && offset_of!(SubmitInfo2, commands) == 40);
    assert!(size_of::<CommandInfo>() == 32 && offset_of!(CommandInfo, command) == 16);
    assert!(offset_of!(CommandBuffer, buf) == 32 && offset_of!(CommandBuffer, len) == 40);
    assert!(offset_of!(CopyBuffer, regions) == 24 && offset_of!(Update, data) == 20);
    assert!(offset_of!(Secondary, commands) == 8);
    assert!(size_of::<QueryWrite>() == 24 && offset_of!(QueryWrite, kind) == 16);
};

unsafe fn bound(buffer: *const Buffer) -> bool {
    !buffer.is_null() && unsafe { !(*buffer).memory.is_null() }
}

unsafe fn mapped(buffer: *const Buffer, offset: u64, size: u64) -> Option<*mut u8> {
    let mut length = 0;
    let mut base = ptr::null_mut();
    unsafe {
        if !bound(buffer) || feo_vk_submit_memory((*buffer).memory, &mut length, &mut base) == 0 {
            return None;
        }
        let start = (*buffer).offset.checked_add(offset)?;
        if start > length || size > length - start || (size != 0 && base.is_null()) {
            return None;
        }
        Some(base.cast::<u8>().wrapping_add(start as usize))
    }
}

// A host transfer is all-or-nothing. Validate the entire batch before any
// write so a later unsupported command can fall back to unmodified GPU input.
// The two passes specialize at compile time and require no transfer list.
const HOST_TRANSFER_LIMIT: u64 = 1024 * 1024;

struct Transfers<'a> {
    idle: bool,
    seen: bool,
    remaining: u64,
    copies: &'a AtomicU64,
}

impl Transfers<'_> {
    unsafe fn run<const APPLY: bool>(&mut self, cb: Command, depth: u8) -> bool {
        unsafe {
            for (op, body) in records(cb) {
                let accepted = match op {
                    BARRIER => continue,
                    EXECUTE => {
                        if depth >= 2 || !secondaries(body).all(|c| self.run::<APPLY>(c, depth + 1))
                        {
                            return false;
                        }
                        continue;
                    }
                    _ if !self.idle => return false,
                    COPY_BUFFER => self.copy::<APPLY>(body.cast()),
                    FILL => self.fill::<APPLY>(&*body.cast()),
                    UPDATE => self.update::<APPLY>(body.cast()),
                    _ => false,
                };
                if !accepted {
                    return false;
                }
                self.seen = true;
            }
        }
        true
    }

    unsafe fn copy<const APPLY: bool>(&mut self, cmd: *const CopyBuffer) -> bool {
        unsafe {
            let (source, destination, count) = ((*cmd).source, (*cmd).destination, (*cmd).count);
            if !APPLY && (!bound(source) || !bound(destination)) {
                return false;
            }
            // Derive the trailing array from the allocation, without
            // narrowing its provenance to a reference to the fixed header.
            let regions = (&raw const (*cmd).regions).cast::<[u64; 3]>();
            for i in 0..count as usize {
                let [src, dst, size] = *regions.add(i);
                if APPLY && size == 0 {
                    continue;
                }
                if !APPLY && size > self.remaining {
                    return false;
                }
                let region = mapped(source, src, size)
                    .and_then(|from| mapped(destination, dst, size).map(|to| (from, to)));
                if APPLY {
                    if let Some((from, to)) = region {
                        // Shared buffers may overlap, including within one binding.
                        ptr::copy(from, to, size as usize);
                    }
                } else {
                    if region.is_none() {
                        return false;
                    }
                    self.remaining -= size;
                }
            }
            if APPLY {
                self.copies.fetch_add(u64::from(count), SeqCst);
            }
        }
        true
    }

    unsafe fn fill<const APPLY: bool>(&mut self, fill: &Fill) -> bool {
        let dst = fill.destination;
        unsafe {
            if !APPLY && (!bound(dst) || fill.offset > (*dst).size) {
                return false;
            }
            let size = if fill.size == u64::MAX {
                ((*dst).size - fill.offset) & !3
            } else {
                fill.size
            };
            if !APPLY {
                if ((*dst).offset.wrapping_add(fill.offset) | size) & 3 != 0
                    || size > self.remaining
                    || mapped(dst, fill.offset, size).is_none()
                {
                    return false;
                }
                self.remaining -= size;
            } else if size != 0 {
                if let Some(to) = mapped(dst, fill.offset, size) {
                    let byte = fill.data as u8;
                    if fill.data == u32::from_ne_bytes([byte; 4]) {
                        ptr::write_bytes(to, byte, size as usize);
                    } else {
                        for i in 0..size as usize / 4 {
                            to.cast::<u32>().add(i).write_unaligned(fill.data);
                        }
                    }
                }
                self.copies.fetch_add(1, SeqCst);
            }
        }
        true
    }

    unsafe fn update<const APPLY: bool>(&mut self, cmd: *const Update) -> bool {
        unsafe {
            let dst = (*cmd).destination;
            let offset = (*cmd).offset;
            let size = u64::from((*cmd).size);
            if !APPLY {
                if size > self.remaining || mapped(dst, offset, size).is_none() {
                    return false;
                }
                self.remaining -= size;
            } else if size != 0 {
                if let Some(to) = mapped(dst, offset, size) {
                    let source = (&raw const (*cmd).data).cast::<u8>();
                    ptr::copy_nonoverlapping(source, to, size as usize);
                }
                self.copies.fetch_add(1, SeqCst);
            }
        }
        true
    }
}

// Every active query needs a visibility slot for each possible encoder
// split. Secondary command buffers participate in the enclosing query.
#[derive(Default)]
struct Capacity {
    queries: u32,
    splits: u32,
    timestamps: u32,
}

impl Capacity {
    unsafe fn count(&mut self, cb: Command, active: &mut bool, depth: u8) {
        unsafe {
            for (op, body) in records(cb) {
                match op {
                    BEGIN_QUERY => {
                        self.queries = self.queries.wrapping_add(1);
                        *active = true;
                    }
                    END_QUERY => *active = false,
                    TIMESTAMP => self.timestamps = self.timestamps.wrapping_add(1),
                    _ => {}
                }
                if *active
                    && matches!(
                        op,
                        BEGIN_PASS
                            | BEGIN_RENDERING
                            | COPY_BUFFER
                            | COPY_TO_IMAGE
                            | COPY_IMAGE
                            | COPY_TO_BUFFER
                            | CLEAR_IMAGE
                            | DISPATCH
                            | FILL
                            | UPDATE
                            | RESOLVE
                            | BLIT
                            | COPY_QUERY
                            | TIMESTAMP
                            | EXECUTE
                            | BARRIER
                            | CLEAR_ATTACHMENTS
                            | DRAW
                            | DRAW_INDEXED
                            | DRAW_INDIRECT
                    )
                {
                    self.splits = self.splits.wrapping_add(1);
                }
                if op == EXECUTE && depth < 2 {
                    for child in secondaries(body) {
                        self.count(child, active, depth + 1);
                    }
                }
            }
        }
    }
}

// Return 1 for an already completed host submit, or 0 with allocation
// counts for Metal. Even a busy queue can accept a barrier-only batch.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_submit_plan(
    batch: Input,
    fence: Fence,
    submitted: u64,
    done: u64,
    copies: *const AtomicU64,
    visibility: *mut u32,
    timestamps: *mut u32,
) -> i32 {
    unsafe {
        let batch = &*batch.cast::<Batch>();
        let mut transfers = Transfers {
            idle: done >= submitted,
            seen: false,
            remaining: HOST_TRANSFER_LIMIT,
            copies: &*copies,
        };
        if batch.walk(|cb| transfers.run::<false>(cb, 0)) {
            if transfers.seen {
                batch.walk(|cb| transfers.run::<true>(cb, 0));
            }
            if let Some(value) = fence.as_ref() {
                value.store(submitted, SeqCst);
            }
            return 1;
        }
        let mut capacity = Capacity::default();
        batch.walk(|cb| {
            capacity.count(cb, &mut false, 0);
            true
        });
        *visibility = if capacity.queries != 0 {
            capacity.queries.wrapping_add(capacity.splits)
        } else {
            0
        };
        *timestamps = capacity.timestamps;
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_submit_encode(batch: Input, encoder: Handle, queries: Handle) {
    unsafe {
        (*batch.cast::<Batch>()).walk(|cmd| {
            feo_vk_submit_replay(encoder, queries, cmd);
            true
        });
    }
}

#[repr(C)]
struct QueryPool {
    kind: u32,
    count: u32,
    values: *mut AtomicU64,
}

#[repr(C)]
struct QueryWrite {
    pool: *const QueryPool,
    index: u32,
    slot: u32,
    kind: u8,
}

// Metal publishes the queue ticket after these writes. Respect replay order
// for multiple starts, occlusion increments and timestamps in a single slot.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_submit_complete(
    writes: *const QueryWrite,
    n: u32,
    visibility: *const u64,
    samples: *const u64,
    sample_count: usize,
    first: u32,
    completed_at: u64,
    error: u64,
) {
    const START: u8 = 1;
    const TIMESTAMP: u8 = 2;
    const FALLBACK: u8 = 3;
    unsafe {
        for i in 0..n as usize {
            let write = &*writes.add(i);
            let result = &*(*write.pool).values.add(write.index as usize);
            match write.kind {
                TIMESTAMP => {
                    let k = write.slot.wrapping_sub(first) as usize;
                    let raw = if !samples.is_null() && k < sample_count {
                        samples.add(k).read_unaligned()
                    } else {
                        error
                    };
                    result.store(
                        if raw != 0 && raw != error {
                            raw
                        } else {
                            completed_at
                        },
                        SeqCst,
                    );
                }
                FALLBACK => result.store(completed_at, SeqCst),
                START => result.store(0, SeqCst),
                _ => {
                    result.fetch_add(visibility.add(write.slot as usize).read_unaligned(), SeqCst);
                }
            }
        }
    }
}
