// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Triangle-fan replay and query copies. The host serializes replay under
//! g_qmu. Recorded commands, handles and index buffers live until submission.
//! The GPU reads indexed fans in one batch per render-encoder stretch.
use core::{
    ffi::c_void,
    mem::{MaybeUninit, offset_of},
    ptr,
    sync::atomic::{AtomicU64, Ordering},
};

type Id = *mut c_void;
type Skip<const N: usize> = MaybeUninit<[u8; N]>;

#[repr(C)]
struct Buffer {
    size: u64,
    usage: u32,
    mem: Id,
    off: u64,
}
#[repr(C)]
struct Pipeline {
    _before: Skip<400>,
    fan: i32,
    restart: u32,
    _rest: Skip<148>,
    eds: u32,
}
#[repr(C)]
struct Replay {
    _prefix: Skip<40>,
    end: *const u8,
    output: Id,
    jobs: *mut Job,
    count: u32,
    capacity: u32,
    next: u32,
    from: *const u8,
    to: *const u8,
    pipe: *const Pipeline,
    _bindings: Skip<1664>,
    ib: *const Buffer,
    ibo: u64,
    index_type: usize,
    size: u32,
    _dynamic: Skip<2948>,
    dynamic_fan: i32,
    _tests: Skip<92>,
    have_primitive: i32,
}
#[repr(C)]
struct Header {
    op: u32,
    size: u32,
}
#[repr(C)]
struct Bind {
    pipe: *const Pipeline,
    compute: i32,
}
#[repr(C)]
struct Index {
    buffer: *const Buffer,
    offset: u64,
    index_type: u32,
}
#[repr(C)]
struct Topology {
    field: u32,
    value: u32,
}
#[repr(C)]
struct Draw {
    count: u32,
    instances: u32,
    first: u32,
    first_instance: u32,
}
#[repr(C)]
struct Indexed {
    count: u32,
    instances: u32,
    first: u32,
    base: i32,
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
    size: u32,
    restart: u32,
    instances: u32,
    base: i32,
    first_instance: u32,
}
#[repr(C)]
struct Job {
    cmd: *const Indexed,
    at: u64,
    ib: *const Buffer,
    params: Fan,
}

const _: () = {
    assert!(size_of::<Job>() == 56 && offset_of!(Job, params) == 24 && size_of::<Fan>() == 32);
    assert!(
        offset_of!(Replay, jobs) == 56
            && offset_of!(Replay, pipe) == 96
            && offset_of!(Replay, ib) == 1768
    );
    assert!(
        offset_of!(Replay, size) == 1792
            && offset_of!(Replay, dynamic_fan) == 4744
            && offset_of!(Replay, have_primitive) == 4840
    );
    assert!(offset_of!(Pipeline, eds) == 556 && size_of::<Indirect>() == 32);
    assert!(size_of::<Draw>() == 16 && size_of::<Indexed>() == 20 && size_of::<QueryCopy>() == 48);
};

unsafe extern "C" {
    fn realloc(p: Id, bytes: usize) -> Id;
    fn feo_vk_record_oom(bytes: usize) -> !;
    fn feo_vk_write_query_result(out: *mut u8, value: u64, available: i32, flags: u32);
}
unsafe extern "C-unwind" {
    fn feo_vk_fan_retry(s: *mut Replay) -> i32;
    fn feo_vk_fan_arrays(s: *mut Replay, x: *const Draw);
    fn feo_vk_fan_batch(s: *mut Replay, jobs: *const Job, n: u32, bytes: u64);
    fn feo_vk_query_blit(s: *mut Replay, src: Id, start: u64, dst: Id, offset: u64, len: usize);
}

#[unsafe(no_mangle)]
extern "C" fn feo_vk_fan_capacity(existing: u64, triangles: u32, limit: u64) -> u64 {
    let needed = u64::from(triangles);
    let mut size = if existing == 0 { 4096 } else { existing };
    while size < needed {
        size *= 2;
    }
    if size > limit / 12 { needed } else { size }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_fan_indices(indices: *mut [u32; 3], triangles: usize) {
    // Vulkan's provoking vertex is on the rim, the shared anchor comes last.
    for i in 0..triangles {
        let rim = i as u32;
        unsafe {
            indices
                .add(i)
                .write([rim.wrapping_add(1), rim.wrapping_add(2), 0])
        };
    }
}

struct Input {
    pipe: *const Pipeline,
    ib: *const Buffer,
    offset: u64,
    size: u32,
    dynamic: Option<bool>,
}
impl Input {
    fn current(state: &Replay) -> Self {
        Self {
            pipe: state.pipe,
            ib: state.ib,
            offset: state.ibo,
            size: state.size,
            dynamic: (state.have_primitive != 0).then_some(state.dynamic_fan != 0),
        }
    }

    unsafe fn job(&self, cmd: *const Indexed, x: &Indexed, bytes: &mut u64) -> Option<Job> {
        if x.count < 3 || x.instances == 0 {
            return None;
        }
        let pipe = unsafe { self.pipe.as_ref() }?;
        let ib = unsafe { self.ib.as_ref() }?;
        let fan = if pipe.eds & 4 != 0 {
            self.dynamic.unwrap_or(pipe.fan != 0)
        } else {
            pipe.fan != 0
        };
        if !fan || ib.mem.is_null() {
            return None;
        }
        let at = *bytes;
        // Indirect draw arguments occupy 32 bytes. Indices follow, with
        // each subsequent job starting at another 32-byte boundary.
        let length = (32 + u64::from(x.count - 2) * 12).next_multiple_of(32);
        *bytes = bytes.checked_add(length)?;
        let offset = ib
            .off
            .wrapping_add(self.offset)
            .wrapping_add(u64::from(x.first) * u64::from(self.size));
        Some(Job {
            cmd,
            at,
            ib: self.ib,
            params: Fan {
                offset,
                count: x.count,
                size: self.size,
                restart: pipe.restart,
                instances: x.instances,
                base: x.base,
                first_instance: x.first_instance,
            },
        })
    }
}

impl Replay {
    unsafe fn append(&mut self, job: Job) {
        if self.count == self.capacity {
            let cap = if self.capacity == 0 {
                16
            } else {
                self.capacity.saturating_mul(2)
            };
            let size = cap as usize * size_of::<Job>();
            let next = unsafe { realloc(self.jobs.cast(), size) };
            if next.is_null() || cap == self.capacity {
                unsafe { feo_vk_record_oom(size) };
            }
            self.jobs = next.cast();
            self.capacity = cap;
        }
        unsafe { self.jobs.add(self.count as usize).write(job) };
        self.count += 1;
    }

    unsafe fn lookup(&mut self, cmd: *const Indexed) -> Option<u64> {
        while self.next < self.count {
            let job = unsafe { &*self.jobs.add(self.next as usize) };
            if job.cmd >= cmd {
                return (job.cmd == cmd).then_some(job.at);
            }
            self.next += 1;
        }
        None
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_fan_scan(
    state: &mut Replay,
    mut cursor: *const u8,
    enabled: u32,
) -> u64 {
    state.count = 0;
    state.next = 0;
    state.from = cursor;
    state.to = cursor;
    if enabled == 0 {
        return 0;
    }
    let mut input = Input::current(state);
    let mut bytes = 0;
    while cursor < state.end {
        let remaining = state.end.addr() - cursor.addr();
        if remaining < size_of::<Header>() {
            break;
        }
        let header = unsafe { &*cursor.cast::<Header>() };
        let size = header.size as usize;
        if size < size_of::<Header>() || size > remaining || !size.is_multiple_of(8) {
            break;
        }
        let len = size - size_of::<Header>();
        let cmd = unsafe { cursor.add(size_of::<Header>()) };
        match header.op {
            4 if len >= size_of::<Bind>() => {
                let bind = unsafe { &*cmd.cast::<Bind>() };
                if bind.compute == 0 {
                    input.pipe = bind.pipe;
                }
            }
            7 if len >= size_of::<Index>() => {
                let index = unsafe { &*cmd.cast::<Index>() };
                input.ib = index.buffer;
                input.offset = index.offset;
                input.size = if index.index_type == 1 { 4 } else { 2 };
            }
            37 if len >= size_of::<Topology>() => {
                let eds = cmd.cast::<Topology>();
                if unsafe { (*eds).field } == 4 {
                    input.dynamic = Some(unsafe { (*eds).value } == 5);
                }
            }
            10 if len >= size_of::<Indexed>() => {
                let draw = cmd.cast::<Indexed>();
                unsafe {
                    if let Some(job) = input.job(draw, &*draw, &mut bytes) {
                        state.append(job);
                    }
                }
            }
            // Bindings, non-indexed draws and dynamic state keep the render
            // encoder alive. Stop before a possible copy, barrier or split.
            5 | 6 | 8 | 9 | 13 | 14 | 17 | 19 | 20 | 22 | 24 | 35 | 36 => (),
            _ => break,
        }
        cursor = unsafe { cursor.add(size) };
    }
    state.to = cursor;
    bytes
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_vk_fan_lookup(state: *mut Replay, cmd: *const Indexed) -> u64 {
    unsafe {
        if (*cmd).count < 3 {
            return u64::MAX;
        }
        if let Some(at) = (*state).lookup(cmd) {
            return at;
        }
        // A previous scan may have stopped at an operation that ultimately
        // kept the same encoder. Resume from the first draw outside the scan.
        if (cmd.cast::<u8>() < (*state).from || cmd.cast::<u8>() >= (*state).to)
            && feo_vk_fan_retry(state) != 0
        {
            return (*state).lookup(cmd).unwrap_or(u64::MAX);
        }
    }
    u64::MAX
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_vk_fan_indirect(
    state: *mut Replay,
    x: &Indirect,
    base: *const u8,
    length: usize,
) {
    if x.count == 0 || base.is_null() {
        return;
    }
    let offset = unsafe { (*x.buffer).off }.checked_add(x.offset);
    let len = if x.indexed != 0 {
        size_of::<Indexed>()
    } else {
        size_of::<Draw>()
    };
    if x.count > 1 && (x.stride as usize) < len {
        return;
    }
    let last = (x.count - 1) as usize * x.stride as usize;
    let Some(start) = offset
        .map(|v| v as usize)
        .filter(|v| *v <= length && last + len <= length - *v)
    else {
        return;
    };
    let args = unsafe { base.add(start) };
    let at = |i: u32| unsafe { args.add(i as usize * x.stride as usize) };
    if x.indexed == 0 {
        for i in 0..x.count {
            let draw = unsafe { at(i).cast::<Draw>().read_unaligned() };
            if draw.count >= 3 && draw.instances != 0 {
                unsafe { feo_vk_fan_arrays(state, &draw) };
            }
        }
    } else {
        let input = Input::current(unsafe { &*state });
        let mut jobs = Vec::new();
        if jobs.try_reserve_exact(x.count as usize).is_err() {
            unsafe { feo_vk_record_oom(x.count as usize * size_of::<Job>()) };
        }
        let mut bytes = 0;
        for i in 0..x.count {
            let draw = unsafe { at(i).cast::<Indexed>().read_unaligned() };
            if let Some(job) = unsafe { input.job(ptr::null(), &draw, &mut bytes) } {
                jobs.push(job);
            }
        }
        if !jobs.is_empty() {
            unsafe { feo_vk_fan_batch(state, jobs.as_ptr(), jobs.len() as u32, bytes) };
        }
    }
}

#[repr(C)]
struct Pool {
    kind: u32,
    count: u32,
    values: *const AtomicU64,
    tickets: *const AtomicU64,
}
#[repr(C)]
struct QueryCopy {
    pool: *const Pool,
    first: u32,
    count: u32,
    dst: *const Buffer,
    off: u64,
    stride: u64,
    flags: u32,
}
#[repr(C)]
struct QueryPlan {
    pending: u64,
    count: u32,
    element: u32,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_vk_query_plan(x: &QueryCopy) -> QueryPlan {
    let pool = unsafe { &*x.pool };
    let count = x.count.min(pool.count.saturating_sub(x.first));
    let mut pending = 0;
    for i in 0..count {
        let ticket = unsafe { (*pool.tickets.add((x.first + i) as usize)).load(Ordering::SeqCst) };
        if ticket != u64::MAX {
            pending = pending.max(ticket);
        }
    }
    let word = if x.flags & 1 != 0 { 8 } else { 4 };
    QueryPlan {
        pending,
        count,
        element: if x.flags & 4 != 0 { 2 * word } else { word },
    }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn feo_vk_query_write(
    state: *mut Replay,
    x: &QueryCopy,
    plan: QueryPlan,
    done: u64,
    bytes: *mut u8,
    src: Id,
    dst: Id,
) {
    if bytes.is_null() {
        return;
    }
    let pool = unsafe { &*x.pool };
    let word = if x.flags & 1 != 0 { 8 } else { 4 };
    let offset = unsafe { (*x.dst).off }.wrapping_add(x.off);
    let elem = plan.element as usize;
    for i in 0..plan.count {
        let k = (x.first + i) as usize;
        let ready = unsafe { (*pool.tickets.add(k)).load(Ordering::SeqCst) } <= done;
        // If PARTIAL is absent, preserve the result word of unavailable
        // queries. An availability word can still be copied independently.
        let skip = if ready || x.flags & 8 != 0 { 0 } else { word };
        if skip == elem {
            continue;
        }
        let value = if ready {
            unsafe { (*pool.values.add(k)).load(Ordering::SeqCst) }
        } else {
            0
        };
        let start = i as usize * elem;
        let off = offset
            .wrapping_add(u64::from(i).wrapping_mul(x.stride))
            .wrapping_add(skip as u64);
        unsafe {
            feo_vk_write_query_result(bytes.add(start), value, i32::from(ready), x.flags);
            feo_vk_query_blit(state, src, (start + skip) as u64, dst, off, elem - skip);
        }
    }
}
