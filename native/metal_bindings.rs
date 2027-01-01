// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Argument block invalidation and binding updates for NVN replay.
//! Replay serializes these calls. The view contains disjoint, fixed-size
//! fields of the renderer's live state. Queue restores replace the values
//! in place, so no index or copy has to be synchronized after a restore.

use core::{
    slice,
    sync::atomic::{AtomicU64, Ordering},
};

const STAGES: usize = 7;
const BUFFERS: usize = 16;
type Generations = [u64; STAGES];

unsafe extern "C" {
    static g_nvn_vp_gen: AtomicU64;
    fn nvn_sparse_read_alias(lo: u64, hi: u64) -> i32;
    fn nvn_sparse_backing_span(addr: u64, size: u64) -> u64;
}

#[repr(C)]
#[derive(Clone, Copy, PartialEq)]
struct Buffer {
    stage: i32,
    index: i32,
    addr: u64,
    size: u64,
}

impl Buffer {
    // The GPU reads uniforms in 256-byte units. An explicitly empty
    // buffer tracks one byte. Overflow always invalidates the slot.
    fn end(self) -> Option<u64> {
        let size = if self.size == 0 {
            1
        } else {
            self.size.checked_add(255)? & !255
        };
        self.addr.checked_add(size)
    }

    fn touches_deferred(self, state: &Bindings) -> bool {
        if *state.deferred <= 0 || self.addr == 0 {
            return false;
        }
        // Binding changes use the recorded extent, before GPU rounding.
        state.sparse_changed()
            || self
                .addr
                .checked_add(self.size.max(1))
                .is_none_or(|end| end > *state.env_lo && self.addr < *state.env_hi)
    }
}

#[repr(C)]
#[derive(Clone, Copy, PartialEq)]
struct VertexRange {
    addr: u64,
    size: u64,
}

#[repr(C)]
struct Slots<'a, T, const N: usize> {
    values: &'a mut [[T; N]; STAGES],
    stage: &'a mut Generations,
    slot: &'a mut [[u64; N]; STAGES],
}

#[repr(C)]
struct Bindings<'a> {
    seq: &'a mut u64,
    gen_all: &'a mut Generations,
    gen_bind: &'a mut Generations,
    gen_nonbuffer: &'a mut Generations,
    gen_deferred: &'a mut Generations,
    gen_size: &'a mut Generations,
    bound: &'a mut [u16; STAGES],
    uniforms: Slots<'a, Buffer, BUFFERS>,
    storage: Slots<'a, Buffer, BUFFERS>,
    textures: Slots<'a, u64, 256>,
    samplers: Slots<'a, u64, 128>,
    deferred: &'a i32,
    has_alias: &'a i32,
    sparse_gen: &'a u64,
    env_lo: &'a u64,
    env_hi: &'a u64,
    vertex: &'a mut [VertexRange; BUFFERS],
    vertex_dirty: &'a mut u32,
    unaligned: &'a mut u32,
    clean: &'a mut u16,
    vertex_ver: &'a u64,
    deferred_ver: &'a u64,
}

const _: () = {
    assert!(size_of::<Buffer>() == 24 && core::mem::offset_of!(Buffer, addr) == 8);
    assert!(size_of::<VertexRange>() == 16);
    assert!(size_of::<Bindings>() == 30 * 8);
    assert!(core::mem::offset_of!(Bindings, vertex) == 24 * 8);
    assert!(core::mem::offset_of!(Bindings, uniforms) == 7 * 8);
    assert!(core::mem::offset_of!(Bindings, deferred) == 19 * 8);
};

impl Bindings<'_> {
    fn sparse_changed(&self) -> bool {
        *self.has_alias != 0 || *self.sparse_gen != unsafe { g_nvn_vp_gen.load(Ordering::Acquire) }
    }

    fn advance(&mut self) -> u64 {
        *self.seq = self.seq.wrapping_add(1);
        *self.seq
    }

    // Every slot affected by the same write on one stage shares a
    // sequence number. As in replay, zero means no number assigned yet.
    #[inline]
    fn invalidate(&mut self, st: usize, reg: usize, seq: &mut u64) {
        if *seq == 0 {
            *seq = self.advance();
            self.uniforms.stage[st] = *seq;
            self.gen_deferred[st] = *seq;
        }
        self.uniforms.slot[st][reg] = *seq;
    }
}

fn physical(addr: u64, size: u64) -> Option<(u64, u64)> {
    let base = unsafe { nvn_sparse_backing_span(addr, size) };
    if base == 0 {
        return None;
    }
    Some((base, base.checked_add(size)?))
}

// Only a sparse write and a sparse binding can alias with disjoint
// virtual addresses. A split or unknown backing is a conservative hit.
#[cold]
fn alias_hit(write: Option<(u64, u64)>, addr: u64, end: u64) -> bool {
    if unsafe { nvn_sparse_read_alias(addr, end) } == 0 {
        return false;
    }
    let Some((lo, hi)) = write else {
        return true;
    };
    physical(addr, end - addr).is_none_or(|(base, limit)| lo < limit && base < hi)
}

#[unsafe(no_mangle)]
extern "C" fn feo_bind_dirty(state: &mut Bindings, lo: u64, hi: u64) -> i32 {
    let sparse = hi > lo && unsafe { nvn_sparse_read_alias(lo, hi) } != 0;
    let backing = if sparse { physical(lo, hi - lo) } else { None };
    let mut hit = false;
    for st in 0..STAGES {
        let mut seq = 0;
        let mut mask = state.bound[st];
        while mask != 0 {
            let reg = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            let b = state.uniforms.values[st][reg];
            if b.addr == 0 {
                continue;
            }
            if b.end().is_none_or(|end| {
                (lo < end && b.addr < hi) || (sparse && alias_hit(backing, b.addr, end))
            }) {
                state.invalidate(st, reg, &mut seq);
                hit = true;
            }
        }
    }
    hit as i32
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_bind_dirty_ranges(
    state: &mut Bindings,
    los: *const u64,
    his: *const u64,
    n: i32,
) {
    if n <= 0 {
        return;
    }
    // The snapshot owns two parallel arrays of n sorted, disjoint ranges.
    let n = n as usize;
    let starts = unsafe { slice::from_raw_parts(los, n) };
    let ends = unsafe { slice::from_raw_parts(his, n) };
    let first = starts[0];
    let last = ends[n - 1];
    for st in 0..STAGES {
        let mut seq = 0;
        // A restored slot may have an address even without a bind bit.
        for reg in 0..BUFFERS {
            let b = state.uniforms.values[st][reg];
            if b.addr == 0 {
                continue;
            }
            if let Some(end) = b.end() {
                if b.addr >= last || end <= first {
                    continue;
                }
                if n > 1 {
                    let i = ends.partition_point(|&hi| hi <= b.addr);
                    if i == n || starts[i] >= end {
                        continue;
                    }
                }
            }
            state.invalidate(st, reg, &mut seq);
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn feo_bind_ubo(state: &mut Bindings, stage: i32, index: i32, addr: u64, size: u64) {
    let (st, reg) = (stage as usize, index as usize);
    if st >= STAGES || reg >= BUFFERS {
        return;
    }
    state.bound[st] |= 1 << reg;
    let b = Buffer {
        stage,
        index,
        addr,
        size,
    };
    let prev = state.uniforms.values[st][reg];
    if prev == b {
        return;
    }
    if prev.size != size || (prev.addr == 0) != (addr == 0) {
        state.gen_size[st] = state.gen_size[st].wrapping_add(1);
    }
    state.uniforms.values[st][reg] = b;
    let seq = state.advance();
    state.uniforms.stage[st] = seq;
    state.uniforms.slot[st][reg] = seq;
    if b.touches_deferred(state) {
        state.gen_deferred[st] = seq;
    }
}

#[unsafe(no_mangle)]
extern "C" fn feo_bind_ssbo(state: &mut Bindings, stage: i32, index: i32, addr: u64, size: u64) {
    let (st, reg) = (stage as usize, index as usize);
    if st >= STAGES || reg >= BUFFERS {
        return;
    }
    let b = Buffer {
        stage,
        index,
        addr,
        size,
    };
    if state.storage.values[st][reg] != b {
        state.storage.values[st][reg] = b;
        let seq = state.advance();
        state.gen_all[st] = seq;
        state.gen_bind[st] = seq;
        state.storage.stage[st] = seq;
        state.storage.slot[st][reg] = seq;
    }
}

impl<const N: usize> Slots<'_, u64, N> {
    fn update(&mut self, stage: usize, first: usize, handles: &[u64], seq: u64) -> bool {
        let range = first..first + handles.len();
        let old = &mut self.values[stage][range.clone()];
        if old == handles {
            return false;
        }
        self.stage[stage] = seq;
        let stamps = &mut self.slot[stage][range];
        for ((dst, stamp), &value) in old.iter_mut().zip(stamps).zip(handles) {
            if *dst != value {
                *dst = value;
                *stamp = seq;
            }
        }
        true
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_bind_handles(
    state: &mut Bindings,
    stage: i32,
    first: i32,
    n: i32,
    data: *const u64,
    sampler: i32,
) {
    let st = stage as usize;
    let limit = if sampler != 0 { 128 } else { 256 };
    if st >= STAGES || first < 0 || !(1..=32).contains(&n) || first > limit - n {
        return;
    }
    // The recorder stores only the live prefix of each 32-handle record.
    // Replay refreshes deferred records before passing this pointer.
    let handles = unsafe { slice::from_raw_parts(data, n as usize) };
    let seq = state.seq.wrapping_add(1);
    let changed = if sampler != 0 {
        state.samplers.update(st, first as usize, handles, seq)
    } else {
        state.textures.update(st, first as usize, handles, seq)
    };
    if changed {
        *state.seq = seq;
        state.gen_all[st] = seq;
        state.gen_bind[st] = seq;
        state.gen_nonbuffer[st] = seq;
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_bind_vertex(
    state: &mut Bindings,
    first: u32,
    count: i32,
    data: *const VertexRange,
    batch: i32,
) {
    let (first, n) = (first as usize, count as usize);
    if n == 0 || n > BUFFERS || first > BUFFERS - n {
        return;
    }
    // A compact record or forwarded draw supplies one local range.
    // Batch records own n ranges and always dirty all recorded slots.
    let ranges = unsafe { slice::from_raw_parts(data, n) };
    if batch == 0 && n == 1 && state.vertex[first] == ranges[0] {
        return;
    }
    state.vertex[first..first + n].copy_from_slice(ranges);
    let mask = ((1u32 << n) - 1) << first;
    *state.vertex_dirty |= mask;

    let check_clean = *state.vertex_ver == *state.deferred_ver;
    let check_alignment = *state.unaligned & 0x10000 == 0;
    if !check_clean && !check_alignment {
        return;
    }
    let mut clean = 0u16;
    let mut unaligned = 0u32;
    for (i, range) in ranges.iter().enumerate() {
        let bit = 1u32 << (first + i);
        if check_clean
            && (range.addr == 0
                || range.size == 0
                || (!state.sparse_changed()
                    && range
                        .addr
                        .checked_add(range.size)
                        .is_some_and(|end| end <= *state.env_lo || range.addr >= *state.env_hi)))
        {
            clean |= bit as u16;
        }
        if range.addr & 3 != 0 && range.size != 0 {
            unaligned |= bit;
        }
    }
    if check_clean {
        *state.clean = (*state.clean & !(mask as u16)) | clean;
    }
    if check_alignment {
        *state.unaligned = (*state.unaligned & !mask) | unaligned;
    }
}
