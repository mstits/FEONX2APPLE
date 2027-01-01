// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Startup pipeline lists. Rows are normalized by the same pinned PSO codec
//! used by live draws. No Objective-C object escapes the caller's ARC scope.
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{CStr, c_char, c_void},
    ptr, slice,
    sync::Arc,
    sync::atomic::{
        AtomicI32, AtomicU32, AtomicU64,
        Ordering::{Relaxed, SeqCst},
    },
};

unsafe extern "C" {
    fn atoi(s: *const c_char) -> i32;
    fn memchr(p: *const c_void, value: i32, len: usize) -> *mut c_void;
}

const GIB: u64 = 1 << 30;

#[unsafe(no_mangle)]
extern "C" fn warm_mac_avail_bytes(limit: u64, footprint: u64, gpu: u64) -> u64 {
    // Zero denotes unavailable telemetry. One denotes an exhausted budget.
    if limit == 0 {
        0
    } else {
        limit.saturating_sub(footprint.max(gpu)).max(1)
    }
}

#[unsafe(no_mangle)]
extern "C" fn warm_skip_community(
    working_set: u64,
    metal4: i32,
    indexed: u32,
    user: i32,
    bundled: usize,
    tool: i32,
    compacting: i32,
    limit: i32,
    manifest: i32,
) -> i32 {
    i32::from(
        (1..6 * GIB).contains(&working_set)
            && metal4 != 0
            && indexed != 0
            && (user != 0 || bundled != 0)
            && (tool | compacting | limit | manifest) == 0,
    )
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_warm_max(s: *const c_char) -> i64 {
    if s.is_null() {
        return 0;
    }
    // Like strtol(..., 10) followed by the end-pointer and range checks,
    // consume leading C whitespace but reject trailing characters.
    let bytes = unsafe { CStr::from_ptr(s) }.to_bytes();
    let start = bytes
        .iter()
        .position(|b| !matches!(b, b' ' | b'\t'..=b'\r'))
        .unwrap_or(bytes.len());
    std::str::from_utf8(&bytes[start..])
        .ok()
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0)
        .max(0)
}

fn floor(avail: u64, ios: bool) -> u64 {
    let mut reserve = avail - avail / 4;
    if ios {
        reserve = reserve.max((avail - avail / 8).min(7 * GIB));
    }
    if avail > GIB {
        reserve.max(GIB)
    } else {
        reserve
    }
}

// All pointers refer to distinct static C atomics. Engine teardown and
// prepare-screen logging use these same cells even outside a warm run.
#[repr(C)]
struct Guard {
    stop: &'static AtomicI32,
    active: &'static AtomicI32,
    level: &'static AtomicI32,
    events: &'static [AtomicU64; 3],
    initial: &'static AtomicU64,
    floor: &'static AtomicU64,
    next: &'static AtomicU64,
}

impl Guard {
    fn pressure(&self, level: i32) -> u64 {
        if level <= 0 {
            return 0;
        }
        let critical = self.events[2].load(SeqCst);
        if level == 1 {
            critical.wrapping_add(self.events[1].load(SeqCst))
        } else {
            critical
        }
    }

    fn sample(&self, now: u64) -> bool {
        let next = self.next.load(Relaxed);
        now >= next
            && self
                .next
                .compare_exchange(next, now.wrapping_add(50_000_000), SeqCst, SeqCst)
                .is_ok()
    }
}

type Read = extern "C" fn() -> u64;

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_warm_begin(
    g: &Guard,
    active: i32,
    ios: i32,
    setting: *const c_char,
    available: Read,
) {
    g.stop.store(0, SeqCst);
    g.active.store(active, SeqCst);
    let level = if active == 0 {
        0
    } else if setting.is_null() || unsafe { *setting } == 0 {
        if ios == 0 { 2 } else { 1 }
    } else {
        match unsafe { atoi(setting) } {
            n @ 0..=2 => n,
            _ => 2,
        }
    };
    g.level.store(level, SeqCst);
    g.initial.store(g.pressure(level), SeqCst);
    let reserve = if active != 0 {
        floor(available(), ios != 0)
    } else {
        0
    };
    g.floor.store(reserve, SeqCst);
    g.next.store(0, SeqCst);
}

#[unsafe(no_mangle)]
extern "C" fn feo_warm_exceeded(
    g: &Guard,
    test_hook: i32,
    clock: Read,
    available: Read,
    log: extern "C" fn(i32, u64, u64),
) -> i32 {
    if g.stop.load(Relaxed) != 0 {
        return 1;
    }
    if g.active.load(Relaxed) == 0 {
        return 0;
    }
    let level = g.level.load(Relaxed);
    let (reason, avail, reserve) = if level > 0 && g.pressure(level) > g.initial.load(SeqCst) {
        (1, 0, 0)
    } else {
        let reserve = g.floor.load(Relaxed);
        if reserve == 0 || (test_hook == 0 && !g.sample(clock())) {
            return 0;
        }
        let avail = available();
        if avail == 0 || avail >= reserve {
            return 0;
        }
        (2, avail, reserve)
    };
    if g.stop.compare_exchange(0, reason, SeqCst, SeqCst).is_ok() {
        log(reason, avail, reserve);
    }
    1
}

// The caller holds the archive recorder lock through the NSData append.
// Invalid lines are reported even if the capture has already closed.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_warm_rec_line(
    s: *const c_char,
    kind: i32,
    active: i32,
    lines: &mut u32,
    render: &mut u32,
    compute: &mut u32,
    uncacheable: &AtomicU32,
) -> usize {
    if s.is_null() || unsafe { *s } == 0 || (active != 0 && *lines >= 4096) {
        uncacheable.fetch_add(1, Relaxed);
        return 0;
    }
    if active == 0 {
        return 0;
    }
    *lines += 1;
    *render += u32::from(kind == 1);
    *compute += u32::from(kind == 2);
    unsafe { CStr::from_ptr(s) }.to_bytes().len()
}

const RENDER: i32 = 1;
const COMPUTE: i32 = 2;
const MESH: i32 = 3;
const KEY_SIZE: usize = 512;
const PAIR_WINDOW: usize = 512;

// Aligned output storage and shader offsets are checked against pso_skey
// in the adapter. Everything after byte 48 is opaque to the scheduler.
#[repr(C, align(8))]
#[derive(Eq, PartialEq, Ord, PartialOrd)]
struct Key([u8; KEY_SIZE]);

// A normalized row is retained both by the deduplication set and by its
// task. Share one immutable allocation, even if the task outlives Seen.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_warm_key_release(p: *const Key) {
    // SAFETY: the NSData deallocator returns the single strong reference
    // transferred by Arc::into_raw in pipeline, possibly on another worker.
    drop(unsafe { Arc::from_raw(p) });
}

// Shared between manifest calls. Seed-only reads update the same normalized
// row sets as live loads, but skip stage lookups and never consume the cap.
#[derive(Default)]
struct Seen {
    compute: BTreeSet<Box<[u8]>>,
    render: BTreeSet<Arc<Key>>,
    mesh: BTreeMap<Box<[u8]>, BTreeSet<Arc<Key>>>,
    stale: BTreeSet<Box<[u8]>>,
    pairs: BTreeMap<[u8; 49], usize>,
    window: usize,
}

#[unsafe(no_mangle)]
extern "C" fn feo_warm_seen_new() -> *mut Seen {
    Box::into_raw(Box::default())
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_warm_seen_free(p: *mut Seen) {
    if !p.is_null() {
        drop(unsafe { Box::from_raw(p) });
    }
}

#[repr(C)]
struct List {
    out: *mut c_void,
    stale: &'static AtomicU64,
    max: i64,
    lines: i64,
    skipped: i64,
    count: usize,
    seed: i32,
    whole: i32,
    capped: i32,
    decode: extern "C" fn(i32, *const u8, *mut Key) -> i32,
    stage: extern "C" fn(*const u8, usize) -> i32,
    emit: extern "C" fn(*mut c_void, usize, i32, *const u8, usize, *const Key),
}

const _: () = {
    assert!(size_of::<List>() == 88);
    assert!(size_of::<Guard>() == 56);
    assert!(size_of::<Key>() == KEY_SIZE);
};

// Use Darwin's vectorized memchr on long hex rows. The field after the
// separator is absent (not empty) only when the separator was not found.
#[inline]
fn split(s: &[u8], sep: u8) -> (&[u8], Option<&[u8]>) {
    let p = unsafe {
        memchr(s.as_ptr().cast(), sep.into(), s.len())
            .cast::<u8>()
            .cast_const()
    };
    if p.is_null() {
        (s, None)
    } else {
        let n = unsafe { p.offset_from_unsigned(s.as_ptr()) };
        (&s[..n], Some(&s[n + 1..]))
    }
}

// NSString's UTF-8 initializer consumes the leading byte order mark. Keep
// raw slices for the ARC callbacks and canonical slices for comparisons.
fn name(raw: &[u8]) -> Option<&[u8]> {
    let s = raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(raw);
    std::str::from_utf8(s).ok().map(|_| s)
}

impl List {
    fn lookup(&self, seen: &mut Seen, raw: &[u8], key: &[u8], vs: Option<u8>) -> i32 {
        let geometry = vs.is_some() && key.len() > 4 && key.ends_with(b"_bgv");
        if geometry && vs != Some(0) {
            return 0;
        }
        let n = if geometry {
            raw.len() - 4
        } else if key.ends_with(b"_b") {
            raw.len() - 2
        } else {
            raw.len()
        };
        let stage = (self.stage)(raw.as_ptr(), n);
        if stage == 0 && seen.stale.insert(key.into()) {
            self.stale.fetch_add(1, SeqCst);
        }
        if geometry && stage != 3 { 0 } else { stage }
    }

    fn full(&mut self) -> bool {
        if self.max > 0 && self.lines >= self.max {
            self.capped = 1;
            self.skipped += 1;
            true
        } else {
            false
        }
    }

    fn compute(&mut self, seen: &mut Seen, raw: &[u8]) -> bool {
        let Some(key) = name(raw) else {
            return false;
        };
        if raw.is_empty()
            || !seen.compute.insert(key.into())
            || self.seed != 0
            || self.lookup(seen, raw, key, None) != 1
            || self.full()
        {
            return false;
        }
        (self.emit)(
            self.out,
            self.count,
            COMPUTE,
            raw.as_ptr(),
            raw.len(),
            ptr::null(),
        );
        self.count += 1;
        true
    }

    fn pipeline(&mut self, seen: &mut Seen, task: Option<&[u8]>, hex: &[u8]) -> bool {
        let mesh = task.is_some();
        if hex.is_empty() || hex.len() > KEY_SIZE * 2 || (mesh && hex.contains(&b'\t')) {
            return false;
        }
        let mut input = [0u8; KEY_SIZE * 2 + 1];
        input[..hex.len()].copy_from_slice(hex);
        let mut key = Key([0; KEY_SIZE]);
        if (self.decode)(mesh.into(), input.as_ptr(), &mut key) == 0 {
            return false;
        }
        let mut task_name = None;
        let rows = if let Some(raw) = task {
            let Some(t) = name(raw) else {
                return false;
            };
            if t != b"-" {
                task_name = Some((raw, t));
            }
            seen.mesh.entry(t.into()).or_default()
        } else {
            &mut seen.render
        };
        let key = Arc::new(key);
        if !rows.insert(Arc::clone(&key)) || self.seed != 0 {
            return false;
        }

        let vs = split(&key.0[..24], 0).0;
        let fs = split(&key.0[24..48], 0).0;
        let Some(v) = name(vs).filter(|v| !v.is_empty()) else {
            return false;
        };
        let vertex = self.lookup(seen, vs, v, (!mesh).then_some(key.0[48]));
        if vertex == 0 {
            return false;
        }
        let f = name(fs);
        let pixel = if let Some(f) = f.filter(|s| !s.is_empty()) {
            let stage = self.lookup(seen, fs, f, None);
            if stage == 0 {
                return false;
            }
            stage
        } else {
            2
        };
        let (task_ptr, task_len) = if let Some((raw, t)) = task_name {
            if t.is_empty() || self.lookup(seen, raw, t, None) != 4 {
                return false;
            }
            (raw.as_ptr(), raw.len())
        } else {
            (ptr::null(), 0)
        };
        if (mesh && (vertex != 5 || pixel != 2)) || self.full() {
            return false;
        }

        let (kind, index) = if mesh {
            (MESH, self.count)
        } else {
            // Match the original NSString pair identity, including absent FS.
            let f = f.unwrap_or(b"(null)");
            // Both source strings end at their first NUL and fit in 24
            // bytes each, so a zero-padded inline key is unambiguous.
            let mut pair = [0; 49];
            pair[..v.len()].copy_from_slice(v);
            pair[v.len()] = b'|';
            pair[v.len() + 1..v.len() + 1 + f.len()].copy_from_slice(f);
            (RENDER, *seen.pairs.entry(pair).or_insert(self.count))
        };
        (self.emit)(
            self.out,
            index,
            kind,
            task_ptr,
            task_len,
            Arc::into_raw(key),
        );
        self.count += usize::from(index == self.count);
        true
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_warm_parse(
    seen: &mut Seen,
    list: &mut List,
    data: *const u8,
    len: usize,
    first: i32,
) -> usize {
    if first != 0 || list.whole == 0 {
        seen.pairs.clear();
        seen.window = 0;
    }
    if len == 0 {
        return 0;
    }
    // SAFETY: NSData keeps this contiguous span live throughout the call.
    let mut rest = unsafe { slice::from_raw_parts(data, len) };
    let mut total = 0;
    while !rest.is_empty() {
        let (line, next) = split(rest, b'\n');
        rest = next.unwrap_or_default();
        if line.is_empty() || line[0] == b'#' {
            continue;
        }
        total += 1;
        // Count every non-comment line remaining in the capped file, even
        // malformed ones. No later files are opened by the driver loop.
        if list.capped != 0 {
            list.skipped += 1;
            continue;
        }
        if line.get(1) != Some(&b'\t') {
            continue;
        }
        let (field, extra) = split(&line[2..], b'\t');
        let accepted = match (line[0], extra) {
            (b'C', _) => list.compute(seen, field),
            (b'R', _) => list.pipeline(seen, None, field),
            (b'M', Some(state)) => list.pipeline(seen, Some(field), state),
            _ => false,
        };
        if accepted {
            list.lines += 1;
            if list.whole == 0 {
                seen.window += 1;
                if seen.window >= PAIR_WINDOW {
                    seen.window = 0;
                    seen.pairs.clear();
                }
            }
        }
    }
    total
}

// NSString pointers are borrowed from the retained input task array. The
// caller reads only index after sorting. Reuse rows, kind and shader for the
// final bottleneck score, tie-break priority and selected shader.
#[repr(C)]
struct Item {
    shader: *const c_void,
    task: *const c_void,
    rows: usize,
    index: usize,
    kind: i32,
}

#[derive(Copy, Clone)]
struct Claim {
    shader: *const c_void,
    tag: i32,
    rows: usize,
    index: usize,
}

type Compare = extern "C" fn(*const c_void, *const c_void, i32) -> i64;

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_warm_order(items: *mut Item, count: usize, compare: Compare) {
    let mut claims = Vec::<Claim>::new();
    if count < 2 || claims.try_reserve_exact(count.saturating_mul(2)).is_err() {
        return;
    }
    // SAFETY: the adapter gives us count initialized records and retains the
    // entire source array across this call. All original indices are unique.
    let items = unsafe { slice::from_raw_parts_mut(items, count) };
    for job in items.iter_mut() {
        let mut claim = |tag, shader: *const c_void, rows| {
            if !shader.is_null() {
                claims.push(Claim {
                    shader,
                    tag,
                    rows,
                    index: job.index,
                });
            }
        };
        match job.kind {
            RENDER => claim(1, job.shader, job.rows),
            MESH => {
                claim(2, job.task, job.rows);
                claim(3, job.shader, job.rows);
            }
            COMPUTE => claim(4, job.shader, 1),
            _ => (),
        }
        job.kind = 0;
        job.rows = 0;
    }
    let by_claim = |a: &Claim, b: &Claim| {
        a.tag
            .cmp(&b.tag)
            .then_with(|| compare(a.shader, b.shader, 1).cmp(&0))
    };
    claims.sort_unstable_by(by_claim);
    for group in claims.chunk_by(|a, b| by_claim(a, b).is_eq()) {
        let total = group
            .iter()
            .fold(0usize, |n, claim| n.wrapping_add(claim.rows));
        for claim in group {
            let job = &mut items[claim.index];
            // Task claims precede mesh claims and win equal row counts.
            if job.kind == 0 || total > job.rows {
                job.kind = claim.tag;
                job.rows = total;
                job.shader = claim.shader;
            }
        }
    }
    items.sort_unstable_by(|a, b| {
        b.rows
            .cmp(&a.rows)
            .then_with(|| {
                if a.rows <= 1 {
                    return std::cmp::Ordering::Equal;
                }
                a.kind
                    .cmp(&b.kind)
                    .then_with(|| compare(a.shader, b.shader, 0).cmp(&0))
            })
            .then(a.index.cmp(&b.index))
    });
}

// The caller owns a dispatch group and retains the task array in each
// block. Workers race only on next and the driver's atomic stop flags.
// During offline prebuild the deferred queue must drain even after stop.
#[unsafe(no_mangle)]
extern "C" fn feo_warm_worker(
    tasks: *mut c_void,
    count: i64,
    offline: i32,
    next: &std::sync::atomic::AtomicI64,
    teardown: &AtomicI32,
    stop: &AtomicI32,
    exceeded: extern "C" fn() -> i32,
    deferred: extern "C" fn(i32) -> i32,
    run: extern "C" fn(*mut c_void, usize),
) {
    let live = offline == 0;
    let ready = || {
        (!live || teardown.load(SeqCst) == 0)
            && stop.load(SeqCst) == 0
            && (!live || exceeded() == 0)
    };
    while ready() {
        if deferred(0) != 0 {
            continue;
        }
        let i = next.fetch_add(1, SeqCst);
        if i >= count {
            break;
        }
        run(tasks, i as usize);
    }
    while (!live || ready()) && deferred(1) != 0 {}
}

#[unsafe(no_mangle)]
extern "C" fn feo_warm_done(done: i64, initial: i64, total: i64) -> i64 {
    done.wrapping_sub(initial).max(0).min(total)
}

const SCREEN_DELAY: u64 = 500_000_000;
const MS: u64 = 1_000_000;
type Sleep = extern "C" fn(u32) -> i32;

#[unsafe(no_mangle)]
extern "C" fn feo_warm_show(elapsed: u64, done: i64, total: i64) -> i32 {
    // Avoid flashing the prepare screen when less than 300 ms remains.
    i32::from(
        elapsed >= SCREEN_DELAY
            && (done == 0
                || elapsed as f64 * total.wrapping_sub(done) as f64 / done as f64 >= 300_000_000.0),
    )
}

#[unsafe(no_mangle)]
extern "C" fn feo_warm_wait(
    timeout_ms: i32,
    running: &AtomicI32,
    clock: Read,
    sleep: Sleep,
) -> i32 {
    if running.load(SeqCst) == 0 {
        return 0;
    }
    let start = clock();
    let elapsed = || clock().wrapping_sub(start) / MS;
    while running.load(SeqCst) != 0 && elapsed() < timeout_ms as u64 {
        sleep(2_000);
    }
    (elapsed() as i32).wrapping_add(1)
}

#[unsafe(no_mangle)]
extern "C" fn feo_warm_poll(
    start: u64,
    total: i32,
    tail_ms: i32,
    running: &AtomicI32,
    stop: &AtomicI32,
    next: &AtomicI32,
    done: &AtomicI32,
    flushing: &AtomicI32,
    pending: extern "C" fn() -> i32,
    clock: Read,
    sleep: Sleep,
    progress: extern "C" fn(*const c_char, i64, i64),
) -> i32 {
    let mut shown = false;
    let active = || running.load(SeqCst) != 0 && stop.load(SeqCst) == 0;
    let mut tick = || {
        sleep(50_000);
        shown = shown || clock().wrapping_sub(start) >= SCREEN_DELAY;
        if shown {
            progress(
                c"Preparing pipelines".as_ptr(),
                done.load(SeqCst).into(),
                total.into(),
            );
        }
    };
    loop {
        let deferred = pending();
        if !active() || (next.load(SeqCst) >= total && deferred == 0) {
            break;
        }
        tick();
    }
    // Bound the wait for compiler jobs after handoff. The final archive
    // flush is allowed to finish so it can be adopted before frame one.
    let tail = clock();
    while active() {
        if flushing.load(SeqCst) == 0
            && clock().wrapping_sub(tail) >= (tail_ms as u64).wrapping_mul(MS)
        {
            break;
        }
        tick();
    }
    shown.into()
}
