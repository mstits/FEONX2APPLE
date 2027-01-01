// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Learn pool ranges from completed Metal store bitmaps. The completion
//! thread updates the set under g_gml_mu. The replay thread takes a private
//! snapshot under the same lock and uses it after releasing the lock.

const MAX: usize = 4096;
const IDLE: u64 = 256;
const STABLE: i32 = 2;
const RING: usize = 16384;
const ENTRIES: usize = 16384;
const STRIDE: usize = 32;
const WORDS: usize = ENTRIES / 32;

#[repr(C)]
struct Learned {
    lo: [u64; MAX],
    hi: [u64; MAX],
    last: [u64; MAX],
    generation: u64,
    logs: u64,
    misses: u64,
    len: i32,
    stable: i32,
    overflow: i32,
}

#[repr(C)]
struct Snapshot {
    lo: [u64; MAX],
    hi: [u64; MAX],
    hot: [u8; MAX],
    len: i32,
    raw: i32,
    submission: u64,
    generation: u64,
    key: u64,
}

// The first submission has no age. Completion can also observe a serial
// later than the replay thread's current submission.
fn cold(last: u64, submission: u64) -> bool {
    last != 0 && last <= submission.saturating_sub(IDLE)
}

// Ranges are sorted, disjoint and half-open. Touching endpoints merge.
// A repeat refreshes its timestamp but only waking a cold range invalidates
// the cached snapshot. Generation changes also cover overflow and growth.
#[unsafe(no_mangle)]
extern "C" fn feo_gml_insert(set: &mut Learned, lo: u64, hi: u64, submission: u64) -> i32 {
    let n = set.len as usize;
    let start = set.hi[..n].partition_point(|&end| end < lo);
    if start < n && set.lo[start] <= lo && hi <= set.hi[start] {
        if cold(set.last[start], submission) {
            set.generation = set.generation.wrapping_add(1);
        }
        set.last[start] = submission;
        return 0;
    }

    set.generation = set.generation.wrapping_add(1);
    let mut end = start;
    while end < n && set.lo[end] <= hi {
        end += 1;
    }
    let (lo, hi) = if start == end {
        if n == MAX {
            set.overflow = 1;
            return -1;
        }
        (lo, hi)
    } else {
        (lo.min(set.lo[start]), hi.max(set.hi[end - 1]))
    };
    if end != start + 1 && end < n {
        for column in [&mut set.lo, &mut set.hi, &mut set.last] {
            column.copy_within(end..n, start + 1);
        }
    }
    set.lo[start] = lo;
    set.hi[start] = hi;
    set.last[start] = submission;
    set.len = (n - end + start + 1) as i32;
    1
}

impl Snapshot {
    // A normal learned set is already canonical. A snapshot supplied with
    // touching or unordered ranges needs its hot bits merged as well. Keep
    // the parallel arrays together without allocating under the mutex.
    fn normalize(&mut self, n: usize) -> usize {
        // Most input is canonical. A full reduction lets the compiler
        // compare adjacent endpoints in parallel on Apple silicon.
        if n <= 1
            || !self.lo[1..n]
                .iter()
                .zip(&self.hi[..n - 1])
                .fold(false, |overlap, (&lo, &prev)| overlap | (lo <= prev))
        {
            return n;
        }
        for i in 1..n {
            let lo = self.lo[i];
            if lo < self.lo[i - 1] {
                let (hi, hot) = (self.hi[i], self.hot[i]);
                let j = self.lo[..i].partition_point(|&a| a <= lo);
                self.lo.copy_within(j..i, j + 1);
                self.hi.copy_within(j..i, j + 1);
                self.hot.copy_within(j..i, j + 1);
                self.lo[j] = lo;
                self.hi[j] = hi;
                self.hot[j] = hot;
            }
        }
        let mut count = 0;
        for i in 0..n {
            let (lo, hi) = (self.lo[i], self.hi[i]);
            if lo >= hi {
                continue;
            }
            if count > 0 && lo <= self.hi[count - 1] {
                self.hi[count - 1] = self.hi[count - 1].max(hi);
                self.hot[count - 1] |= self.hot[i];
            } else {
                self.lo[count] = lo;
                self.hi[count] = hi;
                self.hot[count] = self.hot[i];
                count += 1;
            }
        }
        count
    }
}

// -1 means that writes can land anywhere. Zero is a valid empty prediction.
#[unsafe(no_mangle)]
extern "C" fn feo_gml_snapshot(set: &Learned, snap: &mut Snapshot, submission: u64) -> i32 {
    if set.overflow != 0 || set.stable < STABLE {
        return -1;
    }
    if snap.submission == submission && snap.generation == set.generation && snap.raw == set.len {
        return snap.len;
    }
    rebuild(set, snap, submission)
}

// Keep the replay cache-hit path free of sorting and copying state.
#[inline(never)]
fn rebuild(set: &Learned, snap: &mut Snapshot, submission: u64) -> i32 {
    let n = set.len as usize;
    snap.lo[..n].copy_from_slice(&set.lo[..n]);
    snap.hi[..n].copy_from_slice(&set.hi[..n]);
    for (hot, &last) in snap.hot[..n].iter_mut().zip(&set.last[..n]) {
        *hot = u8::from(!cold(last, submission));
    }
    snap.len = snap.normalize(n) as i32;
    snap.raw = set.len;
    snap.submission = submission;
    snap.generation = set.generation;
    snap.key = snap.key.wrapping_add(1);
    snap.len
}

#[derive(Clone, Copy)]
#[repr(C)]
struct Span {
    lo: u64,
    hi: u64,
}

#[repr(C)]
struct Record {
    fence: u64,
    span: Span,
}

#[repr(C)]
struct Shadows {
    spans: [Span; RING],
    len: i32,
    unchecked: i32,
}

// The renderer holds both g_gml_mu and g_gsr_mu here. Copy just the
// relevant records so replay can resume while the bitmap is processed.
#[unsafe(no_mangle)]
extern "C" fn feo_gml_collect(ring: &[Record; RING], total: u64, fence: u64, out: &mut Shadows) {
    let first = total.saturating_sub(RING as u64);
    let start = first as usize % RING;
    out.unchecked = i32::from(first != 0 && ring[start].fence >= fence);
    // Visit both contiguous pieces in insertion order. This also handles
    // a partial first lap without reading the unused tail of the ring.
    let count = (total - first) as usize;
    let (head, tail) = ring[..count].split_at(start);
    let mut n = 0;
    for records in [tail, head] {
        for record in records {
            if record.fence >= fence {
                out.spans[n] = record.span;
                n += 1;
            }
        }
    }
    out.len = n as i32;
}

// Each bitmap entry contributes at most one event. Save the learned count
// at insertion so the renderer logs only the first few pools, even when a
// later insertion joins many pools. A zero count marks writeback only.
#[repr(C)]
struct Hit {
    index: u16,
    learned: u16,
}

#[repr(C)]
struct Report {
    hits: [Hit; ENTRIES],
    count: i32,
    added: i32,
    shadowed: i32,
}

// The buffers belong to the completed submission. Each set bit names a
// 32-byte map entry whose first two words are the bounds. Only read those
// words. The shader may leave the rest of the entry unused. Return events
// in bit order for the Objective-C writeback and pool-age diagnostics.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_gml_learn(
    set: &mut Learned,
    words: &[u32; WORDS],
    map: *const u8,
    submission: u64,
    predicted: Option<&Shadows>,
    writeback: i32,
    out: &mut Report,
) {
    set.logs = set.logs.wrapping_add(1);
    out.count = 0;
    out.added = 0;
    out.shadowed = 0;
    let shadows = predicted.map_or(&[][..], |s| &s.spans[..s.len as usize]);
    let (groups, []) = words.as_chunks::<4>() else {
        unreachable!()
    };
    // Skip sparse groups a SIMD register at a time.
    'log: for (group, chunk) in groups.iter().enumerate() {
        if *chunk == [0; 4] {
            continue;
        }
        for (word, &value) in chunk.iter().enumerate() {
            let mut bits = value;
            while bits != 0 {
                if set.overflow != 0 && writeback == 0 {
                    break 'log;
                }
                let index = (group * 4 + word) * 32 + bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let span = unsafe { map.add(index * STRIDE).cast::<Span>().read_unaligned() };
                if span.lo >= span.hi {
                    continue;
                }
                let mut learned = 0;
                if set.overflow == 0 && feo_gml_insert(set, span.lo, span.hi, submission) > 0 {
                    out.added += 1;
                    learned = set.len as u16;
                    if shadows.iter().any(|s| span.lo < s.hi && s.lo < span.hi) {
                        out.shadowed += 1;
                    }
                } else if writeback == 0 {
                    continue;
                }
                out.hits[out.count as usize] = Hit {
                    index: index as u16,
                    learned,
                };
                out.count += 1;
            }
        }
    }

    // Once the prediction has settled, later misses expand it without
    // forcing every following draw to wait for another stable interval.
    if out.added > 0 && set.stable < STABLE {
        set.stable = 0;
    } else {
        set.stable = set.stable.saturating_add(1);
    }
    if predicted.is_some() {
        set.misses = set.misses.wrapping_add(out.added as u64);
    }
}
