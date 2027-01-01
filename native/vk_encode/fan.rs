// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Batch indexed fans before opening a render encoder. A restart marker
//! requires serial compaction. Non-indexed fans share a growing index buffer.
use super::*;

const QUERY_COPY: u32 = 32;
const TRIANGLE: usize = 3;
const INDEX_U32: usize = 1;

#[repr(C)]
struct Draw {
    count: u32,
    instances: u32,
    first: u32,
    first_instance: u32,
}

#[repr(C)]
struct Indirect {
    buffer: *const Buffer,
    offset: u64,
    count: u32,
    stride: u32,
    indexed: i32,
}

#[repr(C)]
struct Fan {
    offset: u64,
    count: u32,
    index_size: u32,
    restart: u32,
    instances: u32,
    base: i32,
    first_instance: u32,
}

#[repr(C)]
struct Job {
    command: Id,
    at: u64,
    index: *const Buffer,
    params: Fan,
}

#[repr(C)]
struct QueryCopy {
    pool: Id,
    first: u32,
    count: u32,
    dst: *const Buffer,
    offset: u64,
    stride: u64,
    flags: u32,
}

#[repr(C)]
struct QueryPlan {
    pending: u64,
    count: u32,
    element: u32,
}

const _: () = {
    assert!(size_of::<Fan>() == 32 && size_of::<Job>() == 56 && offset_of!(Job, params) == 24);
    assert!(size_of::<Indirect>() == 32 && size_of::<Draw>() == 16);
    assert!(size_of::<QueryCopy>() == 48 && size_of::<QueryPlan>() == 16);
};

unsafe extern "C" {
    fn feo_vk_fan_capacity(existing: u64, needed: u32, limit: u64) -> u64;
    fn feo_vk_fan_indices(indices: *mut [u32; 3], triangles: usize);
    fn feo_vk_fan_scan(state: Id, cursor: Id, enabled: u32) -> u64;
    fn feo_vk_query_plan(x: &QueryCopy) -> QueryPlan;
}

unsafe extern "C-unwind" {
    fn feo_vk_fan_lookup(state: Id, command: Id) -> u64;
    fn feo_vk_pre_draw(state: Id) -> i32;
    fn feo_vk_fan_indirect(state: Id, command: Id, base: *const u8, length: usize);
    fn feo_vk_query_write(
        state: Id,
        x: &QueryCopy,
        plan: QueryPlan,
        done: u64,
        bytes: *mut u8,
        src: Id,
        dst: Id,
    );
}

// Replay holds the queue mutex. A submitted command buffer retains the old
// index storage even if a later draw grows this cache.
struct Cache {
    indices: Owned,
    triangles: u64,
    pipeline: Owned,
    failed: bool,
}
const fn empty() -> Cache {
    Cache {
        indices: Owned::empty(),
        triangles: 0,
        pipeline: Owned::empty(),
        failed: false,
    }
}
static CACHE: QueueCache<Cache> = QueueCache(UnsafeCell::new(empty()));

pub(super) unsafe fn reset() {
    unsafe { *CACHE.0.get() = empty() }
}

unsafe fn shared(triangles: u32) -> Id {
    unsafe {
        let cache = &mut *CACHE.0.get();
        if u64::from(triangles) > cache.triangles {
            let limit = msg!(device(), "maxBufferLength" => u64);
            let n = feo_vk_fan_capacity(cache.triangles, triangles, limit);
            let buffer = if n <= limit / 12 {
                msg!(device(), "newBufferWithLength:options:" => Id, n * 12 => u64, 0 => usize)
            } else {
                null_mut()
            };
            if buffer.is_null() {
                red_once!(
                    "cannot allocate triangle fan indices (%u triangles)",
                    triangles
                );
                return null_mut();
            }
            feo_vk_fan_indices(msg!(buffer, "contents" => *mut [u32;3]), n as usize);
            cache.indices = Owned(buffer);
            cache.triangles = n;
        }
        cache.indices.0
    }
}

pub(crate) unsafe fn fan_arrays(state: Id, command: Id) {
    unsafe {
        let draw = &*command.cast::<Draw>();
        if draw.count < 3 {
            return;
        }
        let n = draw.count - 2;
        let indices = shared(n);
        if !indices.is_null() {
            let e = (*state.cast::<Replay>()).re;
            msg!(e, "drawIndexedPrimitives:indexCount:indexType:indexBuffer:indexBufferOffset:instanceCount:baseVertex:baseInstance:" => (),
                 TRIANGLE => usize, n as usize * 3 => usize, INDEX_U32 => usize, indices => Id,
                 0 => usize, draw.instances as usize => usize, draw.first as isize => isize, draw.first_instance as usize => usize);
        }
    }
}

unsafe fn pipeline() -> Id {
    unsafe {
        let cache = &mut *CACHE.0.get();
        if cache.pipeline.0.is_null() && !cache.failed {
            let mut error = null_mut();
            let library = host_msl_lib(device(), null_mut(), c"vk_fan".as_ptr(), &mut error);
            cache.pipeline = compute_pipeline(library, c"vk_fan", &mut error);
            if cache.pipeline.0.is_null() {
                cache.failed = true;
                dm_log(c"[dm] [vk] [RED] cannot build the triangle fan conversion (indexed fans are not drawn): %s".as_ptr(), error_text(error));
            }
        }
        cache.pipeline.0
    }
}

// The caller owns the returned +1 buffer, or nil on failure.
unsafe fn convert(cb: Id, jobs: *const Job, count: u32, bytes: u64) -> Id {
    unsafe {
        if count == 0 {
            return null_mut();
        }
        let pso = pipeline();
        if pso.is_null() {
            return null_mut();
        }
        let out = if bytes <= msg!(device(), "maxBufferLength" => u64) {
            msg!(device(), "newBufferWithLength:options:" => Id, bytes => u64, 0 => usize)
        } else {
            null_mut()
        };
        if out.is_null() {
            red_once!("cannot allocate triangle fan indices (%llu bytes)", bytes);
            return null_mut();
        }
        let encoder = msg!(cb, "computeCommandEncoder" => Id);
        msg!(encoder, "setComputePipelineState:" => (), pso => Id);
        let width = msg!(pso, "threadExecutionWidth" => usize);
        for job in std::slice::from_raw_parts(jobs, count as usize) {
            set_buffer(encoder, feo_vk_mem_buf((*job.index).memory), 0, 0);
            set_buffer(encoder, out, job.at as usize + 32, 1);
            set_buffer(encoder, out, job.at as usize, 2);
            msg!(encoder, "setBytes:length:atIndex:" => (), &job.params => *const Fan,
                size_of::<Fan>() => usize, 3 => usize);
            let threads = if job.params.restart != 0 {
                1
            } else {
                job.params.count as usize - 2
            };
            msg!(encoder, "dispatchThreads:threadsPerThreadgroup:" => (),
                Triple(threads, 1, 1) => Triple, Triple(width.min(threads), 1, 1) => Triple);
        }
        msg!(encoder, "endEncoding" => ());
        out
    }
}

unsafe fn draw_converted(state: Id, out: Id, at: u64) {
    unsafe {
        let e = (*state.cast::<Replay>()).re;
        msg!(e, "drawIndexedPrimitives:indexType:indexBuffer:indexBufferOffset:indirectBuffer:indirectBufferOffset:" => (),
            TRIANGLE => usize, INDEX_U32 => usize, out => Id, at + 32 => u64, out => Id, at => u64);
    }
}

pub(crate) unsafe fn fan_prepare(state: Id, header: Id) {
    unsafe {
        let s = state.cast::<Replay>();
        strong(&raw mut (*s).fan_out, null_mut());
        let bytes = feo_vk_fan_scan(state, header, FAN_PIPES.load(Ordering::SeqCst));
        (*s).fan_out = convert((*s).cb, (*s).fan_jobs.cast(), (*s).fan_counts[0], bytes);
        if (*s).fan_out.is_null() {
            (*s).fan_counts[0] = 0;
        }
    }
}

pub(crate) unsafe fn fan_indexed(state: Id, command: Id) {
    unsafe {
        let at = feo_vk_fan_lookup(state, command);
        if at != u64::MAX {
            draw_converted(state, (*state.cast::<Replay>()).fan_out, at);
        }
    }
}

pub(crate) unsafe fn fan_indirect(state: Id, command: Id) {
    unsafe {
        split_submit(state); // finish GPU writes to indirect arguments
        let x = &*command.cast::<Indirect>();
        let b = feo_vk_mem_buf((*x.buffer).memory);
        if x.indexed != 0 || feo_vk_pre_draw(state) != 0 {
            feo_vk_fan_indirect(
                state,
                command,
                msg!(b, "contents" => *const u8),
                msg!(b, "length" => usize),
            );
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_vk_fan_retry(state: Id) -> i32 {
    unsafe {
        end_rp(state, 0);
        (*state.cast::<Replay>()).cut = 1;
        feo_vk_pre_draw(state)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_vk_fan_arrays(state: Id, command: Id) {
    unsafe { fan_arrays(state, command) };
    N_DRAW.fetch_add(1, Ordering::SeqCst);
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_vk_fan_batch(state: Id, jobs: *const Job, n: u32, bytes: u64) {
    unsafe {
        let out = Owned(convert((*state.cast::<Replay>()).cb, jobs, n, bytes));
        if !out.0.is_null() && feo_vk_pre_draw(state) != 0 {
            for job in std::slice::from_raw_parts(jobs, n as usize) {
                draw_converted(state, out.0, job.at);
            }
            N_DRAW.fetch_add(u64::from(n), Ordering::SeqCst);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_vk_query_blit(
    state: Id,
    src: Id,
    start: u64,
    dst: Id,
    off: u64,
    len: usize,
) {
    unsafe {
        msg!(blit(state, QUERY_COPY), "copyFromBuffer:sourceOffset:toBuffer:destinationOffset:size:" => (),
            src => Id, start => u64, dst => Id, off => u64, len => usize);
    }
}

pub(crate) unsafe fn copy_queries(state: Id, command: Id) {
    unsafe {
        let x = &*command.cast::<QueryCopy>();
        let memory = (*x.dst).memory;
        if memory.is_null() {
            red_once!("query results copied into a buffer without bound memory");
            return;
        }
        let plan = feo_vk_query_plan(x);
        if plan.count == 0 {
            return;
        }
        if plan.pending == *(*state.cast::<Replay>()).query.cast::<u64>() {
            split_submit(state);
        } else if plan.pending != 0 && x.flags & 2 != 0 {
            wait_done(plan.pending);
        }
        let done = DONE.load(Ordering::SeqCst);
        let len = plan.count as usize * plan.element as usize;
        let staging =
            Owned(msg!(device(), "newBufferWithLength:options:" => Id, len => usize, 0 => usize));
        if staging.0.is_null() {
            red_once!("cannot allocate staging for query copies");
            return;
        }
        let dst = feo_vk_mem_buf(memory);
        feo_vk_query_write(
            state,
            x,
            plan,
            done,
            msg!(staging.0, "contents" => *mut u8),
            staging.0,
            dst,
        );
    }
}
