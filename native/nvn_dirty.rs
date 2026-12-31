// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! NVN texture pool generations, shared host pages, and write notifications.
//!
//! Faults and pre-write hooks cannot allocate or take the registry lock.
//! Slot blocks and VA buckets have stable addresses until host teardown.
//! Registration, removal and protection serialize through WRITER. Readers
//! pin a slot and recheck its bounds before touching its per-page arrays.
//! As with the C ABI, handles are opaque, valid only in the current host
//! session. Teardown requires guest workers and all hook callers quiescent.
use crate::dirty::{ENTRIES, Entry, feo_dirty_any, feo_dirty_count, feo_dirty_take};
use std::{
    cell::Cell,
    ffi::{c_char, c_void},
    ops::Range,
    ptr::{self, null, null_mut},
    sync::{
        Mutex, MutexGuard,
        atomic::{
            AtomicBool, AtomicPtr, AtomicU8, AtomicU32, AtomicU64, AtomicUsize,
            Ordering::{AcqRel, Acquire, Relaxed, Release, SeqCst},
            fence,
        },
    },
};

type Ptr = *mut c_void;
type Handle = *const Slot;
#[repr(C)]
struct Timebase {
    numer: u32,
    denom: u32,
}
unsafe extern "C" {
    fn dm_log(format: *const c_char, ...);
    fn write(fd: i32, buf: *const c_void, len: usize) -> isize;
    fn dm_fault_hook_register(callback: unsafe extern "C" fn(Ptr, i32, Ptr) -> i32);
    fn dm_guest_write_prep_register(callback: unsafe extern "C" fn(Ptr, usize));
    fn pthread_self() -> Ptr;
    fn pthread_equal(a: Ptr, b: Ptr) -> i32;
    fn sched_yield() -> i32;
    fn getpagesize() -> i32;
    fn mach_timebase_info(info: *mut Timebase) -> i32;
    fn mach_absolute_time() -> u64;
    fn mprotect(base: Ptr, len: usize, prot: i32) -> i32;
    static mach_task_self_: u32;
    fn mach_port_deallocate(task: u32, port: u32) -> i32;
    fn vm_region_64(
        task: u32,
        address: *mut usize,
        size: *mut usize,
        flavor: i32,
        info: *mut i32,
        count: *mut u32,
        object: *mut u32,
    ) -> i32;
}

const READ: i32 = 1;
const WRITE: i32 = 2;
const EXEC: i32 = 4;
const NONE: u8 = 0;
const PROT: u8 = 1;
const BUSY: u8 = 2;
const OPEN: u8 = 3;
const SPARSE: u8 = 1;
const SHADOW: u8 = 2;
static SHIFT: AtomicU32 = AtomicU32::new(14);
static NUMER: AtomicU64 = AtomicU64::new(1);
static DENOM: AtomicU64 = AtomicU64::new(1);

// Both host entry points call this before starting any worker threads.
#[unsafe(no_mangle)]
extern "C" fn feo_nvn_dirty_init() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(initialize);
}
fn initialize() {
    let mut time = Timebase { numer: 1, denom: 1 };
    unsafe {
        SHIFT.store(getpagesize().trailing_zeros(), Relaxed);
        mach_timebase_info(&mut time);
        NUMER.store(time.numer.into(), Relaxed);
        DENOM.store(u64::from(time.denom.max(1)), Relaxed);
        dm_fault_hook_register(on_fault);
        dm_guest_write_prep_register(prep_write);
    }
}

fn page() -> usize {
    1 << SHIFT.load(Relaxed)
}
fn align(a: usize) -> usize {
    a & !(page() - 1)
}
fn nanos(ticks: u64) -> u64 {
    ticks.wrapping_mul(NUMER.load(Relaxed)) / DENOM.load(Relaxed)
}
fn tick() -> u64 {
    unsafe { mach_absolute_time() }
}

static NOW: AtomicU64 = AtomicU64::new(1);
static TOUCHES: AtomicU64 = AtomicU64::new(0);
static FAULTS: AtomicU64 = AtomicU64::new(0);
static PREPS: AtomicU64 = AtomicU64::new(0);
static ADDS: AtomicU64 = AtomicU64::new(0);
static ADD_HEAD: AtomicU64 = AtomicU64::new(0);
static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
static BUSY_LOGGED: AtomicBool = AtomicBool::new(false);
static MP_CALLS: AtomicU64 = AtomicU64::new(0);
static MP_PAGES: AtomicU64 = AtomicU64::new(0);
static MP_TICKS: AtomicU64 = AtomicU64::new(0);
static MP_BEGUN: AtomicU64 = AtomicU64::new(0);
static MP_DONE: AtomicU64 = AtomicU64::new(0);
static PROT_BEGUN: AtomicU64 = AtomicU64::new(0);
static PROT_DONE: AtomicU64 = AtomicU64::new(0);
static OPENED: AtomicU64 = AtomicU64::new(0);
static CHANGED: AtomicU64 = AtomicU64::new(0);
static OWN: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static OWN_WRITES: AtomicU64 = AtomicU64::new(0);
static SPARSE_WRITES: AtomicU64 = AtomicU64::new(0);
static PHYS_WRITES: AtomicU64 = AtomicU64::new(0);
static SHADOW_WRITES: AtomicU64 = AtomicU64::new(0);

fn own_note() {
    let owner = OWN.load(Relaxed);
    if !owner.is_null() && unsafe { pthread_equal(owner, pthread_self()) != 0 } {
        OWN_WRITES.fetch_add(1, SeqCst);
    }
}

fn change_protection(a: usize, len: usize, prot: i32) {
    MP_BEGUN.fetch_add(1, SeqCst);
    let t = tick();
    unsafe { mprotect(a as Ptr, len, prot) };
    MP_DONE.fetch_add(1, SeqCst);
    MP_TICKS.fetch_add(tick().wrapping_sub(t), SeqCst);
    MP_CALLS.fetch_add(1, SeqCst);
    MP_PAGES.fetch_add((len >> SHIFT.load(Relaxed)) as u64, SeqCst);
}

// Darwin VM_REGION_BASIC_INFO_64 is nine natural_t words (4-byte packing).
fn kernel(a: usize) -> Option<[i32; 9]> {
    let mut va = align(a);
    let mut len = 0;
    let mut info = [0; 9];
    let mut count = 9;
    let mut object = 0;
    unsafe {
        let task = mach_task_self_;
        if vm_region_64(
            task,
            &mut va,
            &mut len,
            9,
            info.as_mut_ptr(),
            &mut count,
            &mut object,
        ) != 0
        {
            return None;
        }
        if object != 0 {
            mach_port_deallocate(task, object);
        }
    }
    (va <= align(a)).then_some(info)
}

struct Log {
    head: AtomicU64,
    entries: [Entry; ENTRIES],
    publishing: [AtomicBool; ENTRIES],
    skipped: AtomicU64,
}
impl Log {
    const fn new() -> Self {
        Self {
            head: AtomicU64::new(0),
            publishing: [const { AtomicBool::new(false) }; ENTRIES],
            skipped: AtomicU64::new(0),
            entries: [const {
                Entry {
                    seq: AtomicU64::new(0),
                    page: AtomicUsize::new(0),
                }
            }; ENTRIES],
        }
    }
    fn record(&self, addr: usize) {
        let ticket = self.head.fetch_add(1, Release);
        let i = ticket as usize & (ENTRIES - 1);
        // A paused producer can be lapped. Never let its page overwrite
        // another ticket's published address between a reader's sequence
        // checks. Faults can't wait, so a collision requests a full scan.
        if self.publishing[i].swap(true, Acquire) {
            self.skipped.fetch_max(ticket.wrapping_add(1), Release);
            return;
        }
        let e = &self.entries[i];
        if e.seq.load(Relaxed) <= ticket {
            e.seq.store(0, Relaxed);
            fence(Release);
            e.page.store(addr, Relaxed);
            e.seq.store(ticket.wrapping_add(1), Release);
        }
        self.publishing[i].store(false, Release);
    }
    unsafe fn take(&self, cursor: *mut u64, pages: *mut usize, max: usize) -> i32 {
        // SAFETY: both callers follow the header's output buffer contract.
        let result =
            unsafe { feo_dirty_take(self.entries.as_ptr(), &self.head, cursor, pages, max) };
        if result < 0 && self.skipped.load(Acquire) > unsafe { *cursor } {
            // A skipped ticket will never finish. Don't keep retrying it.
            unsafe {
                *cursor = self.head.load(Acquire);
            }
        }
        result
    }
    fn reset(&self) {
        for e in &self.entries {
            e.seq.store(0, Relaxed);
            e.page.store(0, Relaxed);
        }
        self.head.store(0, Relaxed);
        self.skipped.store(0, Relaxed);
    }
}
static LOG: Log = Log::new();
static SPARSE_LOG: Log = Log::new();

const BLOCK: usize = 1024;
const BLOCKS: usize = 256;
const CAP: usize = BLOCK * BLOCKS;
static TABLE: [AtomicPtr<Slot>; BLOCKS] = [const { AtomicPtr::new(null_mut()) }; BLOCKS];
static USED: AtomicUsize = AtomicUsize::new(0);
static EPOCH: AtomicU64 = AtomicU64::new(0);

// Each published block owns BLOCK elements until teardown. All access to
// array storage goes through a pin or through the sole registry writer.
#[derive(Default)]
struct Slot {
    live: AtomicBool,
    pins: AtomicUsize,
    base: AtomicUsize,
    end: AtomicUsize,
    mem: AtomicUsize,
    pages: AtomicPtr<Pages>,
    born: AtomicU64,
    max_gen: AtomicU64,
    version: AtomicU64,
}
struct Pages {
    states: Box<[AtomicU8]>,
    generations: Box<[AtomicU64]>,
    watch: AtomicPtr<AtomicU8>,
}
fn zeros<T: Default>(n: usize) -> Box<[T]> {
    std::iter::repeat_with(T::default).take(n).collect()
}
impl Drop for Pages {
    fn drop(&mut self) {
        let w = *self.watch.get_mut();
        if !w.is_null() {
            // SAFETY: only the retiring writer destroys the buffer, after
            // the last pin. The watch array always has the same capacity.
            unsafe {
                drop(Box::from_raw(ptr::slice_from_raw_parts_mut(
                    w,
                    self.states.len(),
                )))
            }
        }
    }
}
impl Pages {
    fn watches(&self) -> Option<&[AtomicU8]> {
        let w = self.watch.load(Acquire);
        // SAFETY: published once per buffer, reclaimed with the buffer.
        (!w.is_null()).then(|| unsafe { std::slice::from_raw_parts(w, self.states.len()) })
    }
    fn arm(&self, pages: Range<usize>, bits: u8) {
        if bits == 0 {
            return;
        }
        // Only the writer can install a watch array.
        let watch = self.watches().unwrap_or_else(|| {
            let w = Box::leak(zeros(self.states.len()));
            self.watch.store(w.as_mut_ptr(), Release);
            w
        });
        for flags in &watch[pages] {
            flags.fetch_or(bits, Release);
        }
    }
}

fn slot(i: usize) -> &'static Slot {
    // SAFETY: slot numbers are published (in USED or the VA index) after
    // block allocation. Callers cannot retain references across teardown.
    let base = TABLE[i / BLOCK].load(Acquire);
    unsafe { &*base.add(i % BLOCK) }
}

struct Pin<'a>(&'a Slot);
impl Drop for Pin<'_> {
    fn drop(&mut self) {
        self.0.pins.fetch_sub(1, Release);
    }
}

impl Slot {
    fn base(&self) -> usize {
        self.base.load(Relaxed)
    }
    fn end(&self) -> usize {
        self.end.load(Relaxed)
    }
    fn contains(&self, a: usize, e: usize) -> bool {
        self.base() <= a && self.end() >= e
    }
    fn overlaps(&self, a: usize, e: usize) -> bool {
        self.base() < e && self.end() > a && self.base() < self.end()
    }
    fn pin(&self) -> Option<Pin<'_>> {
        if !self.live.load(Relaxed) {
            return None;
        }
        // The increment and second live read pair with retirement's live
        // clear and reuse's pin read. Neither side may miss the other.
        self.pins.fetch_add(1, SeqCst);
        let pin = Pin(self);
        self.live.load(SeqCst).then_some(pin)
    }
    fn pages(&self) -> &Pages {
        // SAFETY: called only with WRITER held or a live pin. Reallocation
        // is exclusive to a retired, unpinned slot under WRITER.
        unsafe { &*self.pages.load(Relaxed) }
    }
    fn prepare(&self, n: usize) {
        let old = self.pages.load(Relaxed);
        // SAFETY: retirement prevents new pins and registration waited
        // for all readers. On reuse, clear only the new active prefix.
        if let Some(p) = unsafe { old.as_mut() } {
            if p.states.len() >= n {
                for v in &mut p.states[..n] {
                    *v.get_mut() = 0;
                }
                for v in &mut p.generations[..n] {
                    *v.get_mut() = 0;
                }
                if let Some(w) = p.watches() {
                    for v in &w[..n] {
                        v.store(0, Relaxed);
                    }
                }
                return;
            }
            unsafe {
                drop(Box::from_raw(old));
            }
        }
        let p = Box::new(Pages {
            states: zeros(n),
            generations: zeros(n),
            watch: AtomicPtr::new(null_mut()),
        });
        self.pages.store(Box::into_raw(p), Relaxed);
    }
    fn indices(&self, a: usize, e: usize) -> Range<usize> {
        let b = self.base();
        let shift = SHIFT.load(Relaxed);
        ((a.max(b) - b) >> shift)..(((e.min(self.end()) - 1 - b) >> shift) + 1)
    }
    fn address(&self, p: usize) -> usize {
        self.base() + (p << SHIFT.load(Relaxed))
    }
    fn state(&self, p: usize) -> &AtomicU8 {
        &self.pages().states[p]
    }
    fn stamp(&self, p: usize, clear: bool) {
        let g = NOW.fetch_add(1, SeqCst).wrapping_add(1);
        self.pages().generations[p].store(g, SeqCst);
        self.max_gen.fetch_max(g, Release);
        LOG.record(self.address(p));
        // Invalidate any clean result taken between reservation and store.
        NOW.fetch_add(1, SeqCst);
        self.version.fetch_add(1, SeqCst);
        if let Some(w) = self.pages().watches() {
            let bits = if clear {
                w[p].swap(0, AcqRel)
            } else {
                w[p].load(Acquire)
            };
            if bits & SPARSE != 0 {
                SPARSE_LOG.record(self.address(p));
                SPARSE_WRITES.fetch_add(1, SeqCst);
                PHYS_WRITES.fetch_add(1, SeqCst);
            }
            if bits & SHADOW != 0 {
                SHADOW_WRITES.fetch_add(1, SeqCst);
            }
        }
    }
}

// Sparse two-level VA directory. Small pools use buckets of 2 MiB. Large
// ones use a compact secondary list. If it fills, use complete scans until
// the last unindexed pool is retired. Zero is empty, other entries are i+1.
const BUCKET_SHIFT: usize = 21;
const BUCKET: usize = 1 << BUCKET_SHIFT;
const L1_BITS: usize = 13;
const L1: usize = 1 << L1_BITS;
const L0: usize = 1 << (48 - L1_BITS - BUCKET_SHIFT);
const BIG: usize = 256;
#[derive(Default)]
struct Chunk {
    next: AtomicPtr<Chunk>,
    slots: [AtomicU32; 14],
}
type Level = [AtomicPtr<Chunk>];
static DIRECTORY: [AtomicPtr<AtomicPtr<Chunk>>; L0] = [const { AtomicPtr::new(null_mut()) }; L0];
static LARGE: [AtomicU32; BIG] = [const { AtomicU32::new(0) }; BIG];
static N_LARGE: AtomicUsize = AtomicUsize::new(0);
static FALLBACK: AtomicUsize = AtomicUsize::new(0);

fn bucket(b: usize, create: bool) -> Option<&'static AtomicPtr<Chunk>> {
    let l0 = DIRECTORY.get(b >> L1_BITS)?;
    let mut level = l0.load(Acquire);
    if level.is_null() {
        if !create {
            return None;
        }
        // A single writer creates levels. Both levels are retained until
        // teardown, including buckets with no more active pools.
        let entries: Box<Level> = zeros(L1);
        level = Box::into_raw(entries).cast();
        l0.store(level, Release);
    }
    Some(unsafe { &*level.add(b & (L1 - 1)) })
}
fn chunks(b: usize) -> impl Iterator<Item = &'static Chunk> {
    let mut next = bucket(b, false).map_or(null_mut(), |head| head.load(Acquire));
    std::iter::from_fn(move || {
        // SAFETY: the linked list is append-only until teardown.
        let c = unsafe { next.as_ref() }?;
        next = c.next.load(Acquire);
        Some(c)
    })
}
fn update_index(i: usize, r: &Slot, add: bool) {
    let (base, end) = (r.base(), r.end());
    let code = (i + 1) as u32;
    let find = if add { 0 } else { code };
    let put = if add { code } else { 0 };
    if end > base && end - base < (64 << 20) && end <= 1 << 48 {
        for b in (base >> BUCKET_SHIFT)..=((end - 1) >> BUCKET_SHIFT) {
            if let Some(entry) = chunks(b)
                .flat_map(|c| &c.slots)
                .find(|s| s.load(Relaxed) == find)
            {
                entry.store(put, Release);
            } else if add {
                let head = bucket(b, true).unwrap();
                let c = Box::<Chunk>::default();
                c.next.store(head.load(Relaxed), Relaxed);
                c.slots[0].store(code, Relaxed);
                head.store(Box::into_raw(c), Release);
            }
        }
    } else if let Some(k) = LARGE.iter().position(|s| s.load(Relaxed) == find) {
        LARGE[k].store(put, Release);
        if add {
            N_LARGE.fetch_max(k + 1, Release);
        }
    } else if add {
        FALLBACK.fetch_add(1, Release);
    } else {
        FALLBACK.fetch_sub(1, Release);
    }
}
fn encoded(entries: &[AtomicU32]) -> impl Iterator<Item = usize> {
    entries
        .iter()
        .filter_map(|v| (v.load(Acquire) as usize).checked_sub(1))
}
fn large() -> impl Iterator<Item = usize> {
    encoded(&LARGE[..N_LARGE.load(Acquire)])
}
fn indexed(a: usize) -> bool {
    a < 1 << 48 && FALLBACK.load(Acquire) == 0
}

fn at(a: usize, linear: bool, mut visit: impl FnMut(usize, &'static Slot) -> bool) {
    let mut hit = |i| {
        let r = slot(i);
        r.live.load(Acquire) && visit(i, r)
    };
    if !linear && indexed(a) {
        chunks(a >> BUCKET_SHIFT)
            .flat_map(|c| encoded(&c.slots))
            .chain(large())
            .any(hit);
    } else {
        (0..USED.load(SeqCst)).any(&mut hit);
    }
}
fn across(a: usize, e: usize, mut visit: impl FnMut(usize, usize, usize)) {
    if e <= a {
        return;
    }
    let n = USED.load(SeqCst);
    let (first, last) = (a >> BUCKET_SHIFT, (e - 1) >> BUCKET_SHIFT);
    if indexed(e - 1) && last - first <= n {
        for b in first..=last {
            let lo = b << BUCKET_SHIFT;
            for i in chunks(b).flat_map(|c| encoded(&c.slots)) {
                visit(i, a.max(lo), e.min(lo + BUCKET));
            }
        }
        for i in large() {
            visit(i, a, e);
        }
    } else {
        for i in 0..n {
            visit(i, a, e);
        }
    }
}

// Cache only range selection. Restrict future hits to starts/ends that
// cannot select a previously excluded earlier slot. A stable even epoch
// is required on both sides of every lookup, including cache insertion.
#[derive(Clone, Copy, Default)]
struct Span {
    i: usize,
    base: usize,
    end: usize,
    upper: usize,
    lower: usize,
    epoch: u64,
}
struct Cache {
    next: Cell<usize>,
    entries: [Cell<Span>; 8],
}
thread_local! {
    static CACHE: Cache = const { Cache{next:Cell::new(0), entries:[const {Cell::new(Span{i:0,base:0,end:0,upper:0,lower:0,epoch:0})};8]} };
}
fn find(a: usize, e: usize) -> Option<usize> {
    let epoch = EPOCH.load(Acquire);
    let stable = || epoch & 1 == 0 && EPOCH.load(Acquire) == epoch;
    CACHE.with(|cache| {
        let next = cache.next.get();
        if epoch & 1 == 0 {
            for offset in 1..=8 {
                let s = cache.entries[next.wrapping_sub(offset) & 7].get();
                if s.epoch == epoch
                    && a >= s.base
                    && e <= s.end
                    && a < s.upper
                    && e > s.lower
                    && stable()
                {
                    return Some(s.i);
                }
            }
        }
        let direct = e > a && indexed(a);
        let lo = if direct { a & !(BUCKET - 1) } else { 0 };
        let mut s = Span {
            i: CAP,
            upper: if direct { lo + BUCKET } else { usize::MAX },
            epoch,
            ..Span::default()
        };
        at(a, !direct, |i, r| {
            if i >= s.i {
                return false;
            }
            let (base, end) = (r.base(), r.end());
            if a < base {
                s.upper = s.upper.min(base);
            } else if e > end {
                s.lower = s.lower.max(end);
            } else {
                s.i = i;
                s.base = lo.max(base);
                s.end = end;
                return !direct || i == 0;
            }
            false
        });
        if s.i == CAP {
            return None;
        }
        if stable() {
            cache.entries[next & 7].set(s);
            cache.next.set(next.wrapping_add(1));
        }
        Some(s.i)
    })
}

fn pin_span(kept: Handle, a: usize, e: usize) -> Option<Pin<'static>> {
    // SAFETY: a non-null handle was returned by this registry during the
    // current session. It may be retired or reused, hence the recheck.
    if let Some(r) = unsafe { kept.as_ref() }
        && let Some(pin) = r.pin()
        && r.contains(a, e)
    {
        return Some(pin);
    }
    for _ in 0..4 {
        let r = slot(find(a, e)?);
        if let Some(pin) = r.pin()
            && r.contains(a, e)
        {
            return Some(pin);
        }
    }
    None
}
fn prefix(cur: usize, e: usize) -> Option<Pin<'static>> {
    for _ in 0..4 {
        let mut best = None;
        let mut high = 0;
        at(cur, false, |_, r| {
            let end = r.end();
            if r.base() <= cur && cur < end && end > high {
                best = Some(r);
                high = end;
                return high >= e;
            }
            false
        });
        let r = best?;
        if let Some(pin) = r.pin()
            && r.base() <= cur
            && cur < r.end()
        {
            return Some(pin);
        }
    }
    None
}

// BUSY brackets the OS call. Nobody can publish NONE (writable) or PROT
// (read-only) until its mprotect has landed. Never hold a partial release
// run across a wait for another page.
impl Slot {
    fn wait(&self, p: usize) -> bool {
        let state = self.state(p);
        let mut start = 0;
        let mut n = 0usize;
        while state.load(SeqCst) == BUSY {
            n = n.wrapping_add(1);
            if n & 1023 != 0 {
                continue;
            }
            let now = tick();
            if start == 0 {
                start = now;
            }
            if nanos(now.wrapping_sub(start)) > 2_000_000_000 {
                if !BUSY_LOGGED.swap(true, SeqCst) {
                    // The signal path can interrupt stdio itself. Keep the
                    // diagnostic on the stack and avoid its stream lock.
                    let mut msg = *b"[dm] [RED] dirty-page tracking: page 0x0000000000000000 stuck 'busy' for over 2000 ms (the thread changing its protection has not finished), no longer waiting\n";
                    let start = b"[dm] [RED] dirty-page tracking: page 0x".len();
                    let addr = self.address(p);
                    for k in 0..16 {
                        msg[start + k] = b"0123456789abcdef"[(addr >> (4 * (15 - k))) & 15];
                    }
                    unsafe {
                        write(2, msg.as_ptr().cast(), msg.len());
                    }
                }
                return false;
            }
            unsafe {
                sched_yield();
            }
        }
        true
    }
    fn claim(&self, p: usize, expected: u8) -> Result<(), u8> {
        self.state(p)
            .compare_exchange(expected, BUSY, SeqCst, SeqCst)
            .map(|_| ())
    }
    fn take(&self, p: usize) -> Result<(), u8> {
        // close can complete between the two CASes. In that case the
        // host write must still release the newly protected page.
        loop {
            match self.claim(p, PROT) {
                Err(OPEN) => match self.claim(p, OPEN) {
                    Err(PROT) => continue,
                    result => return result,
                },
                result => return result,
            }
        }
    }
    fn release(&self, p: usize, count: &AtomicU64) -> bool {
        loop {
            match self.take(p) {
                Ok(()) => {
                    change_protection(self.address(p), page(), READ | WRITE);
                    self.stamp(p, true);
                    own_note();
                    self.state(p).store(NONE, SeqCst);
                    count.fetch_add(1, SeqCst);
                    return true;
                }
                Err(BUSY) if self.wait(p) => continue,
                _ => return false,
            }
        }
    }
    fn release_many(&self, pages: Range<usize>) -> bool {
        let mut any = false;
        let mut run = pages.start;
        for i in pages.start..=pages.end {
            let status = if i < pages.end {
                self.take(i)
            } else {
                Err(NONE)
            };
            if status.is_ok() {
                continue;
            }
            if i > run {
                change_protection(self.address(run), (i - run) * page(), READ | WRITE);
                for p in run..i {
                    self.stamp(p, true);
                    self.state(p).store(NONE, SeqCst);
                }
                PREPS.fetch_add((i - run) as u64, SeqCst);
                any = true;
            }
            if status == Err(BUSY) {
                any |= self.release(i, &PREPS);
            }
            run = i + 1;
        }
        any
    }
}

// A diagnostic read fault must preserve NVN's write trap, including a
// sibling pool sharing this host page. As in on_fault, avoid locks and TLS.
pub(crate) fn write_protected(a: usize) -> bool {
    let mut protected = false;
    at(a, false, |_, r| {
        if let Some(_pin) = r.pin()
            && r.base() <= a
            && a < r.end()
        {
            let p = (a - r.base()) >> SHIFT.load(Relaxed);
            protected = matches!(r.state(p).load(SeqCst), PROT | BUSY);
        }
        protected
    });
    protected
}

extern "C" fn on_fault(addr: Ptr, write: i32, _context: Ptr) -> i32 {
    if write == 0 {
        return 0;
    }
    let a = addr as usize;
    let mut claimed = false;
    for _ in 0..1000 {
        let done = MP_DONE.load(SeqCst);
        let pdone = PROT_DONE.load(SeqCst);
        let mut ours = false;
        at(a, false, |_, r| {
            if r.base() <= a
                && a < r.end()
                && let Some(_pin) = r.pin()
                && r.base() <= a
                && a < r.end()
            {
                ours |= r.release((a - r.base()) >> SHIFT.load(Relaxed), &FAULTS);
            }
            false
        });
        if ours {
            claimed = true;
            if PROT_BEGUN.load(SeqCst) == pdone {
                return 1;
            }
        } else if claimed || kernel(a).is_some_and(|bi| bi[0] & (WRITE | EXEC) == WRITE) {
            // A pool might already have been retired since the CPU fault.
            return 1;
        } else if MP_BEGUN.load(SeqCst) == done {
            return 0;
        }
    }
    claimed.into()
}
extern "C" fn prep_write(addr: Ptr, len: usize) {
    let a = addr as usize;
    let Some(e) = a.checked_add(len).filter(|&e| e > a) else {
        return;
    };
    let mut inside = false;
    for _ in 0..1000 {
        let done = PROT_DONE.load(SeqCst);
        let mut released = false;
        across(a, e, |i, lo, hi| {
            let r = slot(i);
            if r.live.load(Acquire)
                && r.overlaps(lo, hi)
                && let Some(_pin) = r.pin()
                && r.overlaps(lo, hi)
            {
                inside = true;
                released |= r.release_many(r.indices(lo, hi));
            }
        });
        if !released || PROT_BEGUN.load(SeqCst) == done {
            break;
        }
    }
    if inside {
        own_note();
    }
}

// Writer-only metadata never needs to be read by the signal path.
#[derive(Default)]
struct Metadata {
    shared: usize,
    visited: u64,
    first: usize,
    limit: usize,
}
impl Metadata {
    fn cover(&mut self, first: usize, limit: usize) {
        self.first = self.first.min(first);
        self.limit = self.limit.max(limit);
    }
}
struct OpenPage {
    slot: usize,
    p: usize,
    hash: u64,
}
const ADD_ENTRIES: usize = 64;
struct Writer {
    free: usize,
    overflow: bool,
    visit: u64,
    added: [[usize; 2]; ADD_ENTRIES],
    meta: Vec<Metadata>,
    overlaps: Vec<usize>,
    taken: Vec<(usize, usize)>,
    opened: Vec<OpenPage>,
}
impl Writer {
    const fn new() -> Self {
        Self {
            free: 0,
            overflow: false,
            visit: 0,
            added: [[0; 2]; ADD_ENTRIES],
            meta: Vec::new(),
            overlaps: Vec::new(),
            taken: Vec::new(),
            opened: Vec::new(),
        }
    }
    fn collect(&mut self, a: usize, e: usize) {
        self.overlaps.clear();
        self.visit = self.visit.wrapping_add(1);
        across(a, e, |i, _, _| {
            let r = slot(i);
            if r.live.load(Acquire) && self.meta[i].visited != self.visit {
                self.meta[i].visited = self.visit;
                if r.overlaps(a, e) {
                    self.overlaps.push(i);
                }
            }
        });
    }
    fn allocate(&mut self) -> Option<usize> {
        let n = self.meta.len();
        let mut pinned = None;
        let mut i = n;
        for k in self.free..n {
            let r = slot(k);
            if r.live.load(Acquire) {
                continue;
            }
            if r.pins.load(SeqCst) == 0 {
                i = k;
                break;
            }
            pinned.get_or_insert(k);
        }
        if i == CAP {
            i = pinned?;
        }
        if i == n {
            if i.is_multiple_of(BLOCK) {
                let block: Box<[Slot]> = zeros(BLOCK);
                TABLE[i / BLOCK].store(Box::into_raw(block).cast(), Release);
            }
            self.meta.push(Metadata::default());
        }
        self.free = pinned.filter(|&p| p < i).unwrap_or(i + 1);
        Some(i)
    }
}
static WRITER: Mutex<Writer> = Mutex::new(Writer::new());
fn writer() -> MutexGuard<'static, Writer> {
    WRITER.lock().unwrap_or_else(|e| e.into_inner())
}

#[unsafe(no_mangle)]
extern "C" fn nvn_dirty_add_range(mem: usize, size: usize) {
    ADDS.fetch_add(1, SeqCst);
    let base = align(mem);
    let Some(end) = mem
        .checked_add(size)
        .and_then(|e| e.checked_add(page() - 1))
        .map(align)
    else {
        return;
    };
    let mut w = writer();
    let Some(i) = w.allocate() else {
        if !w.overflow {
            w.overflow = true;
            unsafe {
                dm_log(
                    c"[dm] [RED] dirty-page tracking ranges are full (%d), pool %p not tracked"
                        .as_ptr(),
                    CAP as i32,
                    mem as Ptr,
                );
            }
        }
        return;
    };
    EPOCH.fetch_add(1, SeqCst);
    PEAK.fetch_max(LIVE.fetch_add(1, SeqCst) + 1, SeqCst);
    let r = slot(i);
    while r.pins.load(SeqCst) != 0 {
        unsafe {
            sched_yield();
        }
    }
    r.prepare((end - base) >> SHIFT.load(Relaxed));
    r.base.store(base, Relaxed);
    r.end.store(end, Relaxed);
    r.mem.store(mem, Relaxed);
    r.max_gen.store(0, Relaxed);
    r.born
        .store(NOW.fetch_add(1, SeqCst).wrapping_add(1), Relaxed);
    NOW.fetch_add(1, SeqCst);
    r.version.fetch_add(1, SeqCst);
    w.collect(base, end);
    for k in 0..w.overlaps.len() {
        let j = w.overlaps[k];
        w.meta[j].shared += 1;
    }
    w.meta[i] = Metadata {
        shared: w.overlaps.len(),
        first: usize::MAX,
        ..Metadata::default()
    };
    update_index(i, r, true);
    USED.store(w.meta.len(), SeqCst);
    r.live.store(true, Release);
    EPOCH.fetch_add(1, SeqCst);
    let head = ADD_HEAD.load(Relaxed);
    w.added[head as usize % ADD_ENTRIES] = [base, end];
    ADD_HEAD.store(head.wrapping_add(1), Release);
}

#[unsafe(no_mangle)]
extern "C" fn nvn_dirty_remove_range(mem: usize) {
    let mut w = writer();
    let mut found = None;
    for linear in [false, true] {
        at(mem, linear, |i, r| {
            if r.mem.load(Relaxed) == mem {
                found = Some(i);
                true
            } else {
                false
            }
        });
        if found.is_some() {
            break;
        }
    }
    let Some(i) = found else {
        return;
    };
    let r = slot(i);
    let (base, end) = (r.base(), r.end());
    EPOCH.fetch_add(1, SeqCst);
    prep_write(base as Ptr, end - base);
    if w.meta[i].shared != 0 {
        w.collect(base, end);
        for k in 0..w.overlaps.len() {
            let j = w.overlaps[k];
            if j != i {
                w.meta[j].shared -= 1;
            }
        }
    }
    r.live.store(false, SeqCst);
    update_index(i, r, false);
    w.free = w.free.min(i);
    r.version.fetch_add(1, SeqCst);
    LIVE.fetch_sub(1, SeqCst);
    EPOCH.fetch_add(1, SeqCst);
}

// The normal single-pool path needs no scratch space. Coalesce consecutive
// writable pages into a single protection call and rearm watches after it.
fn protect_range(meta: &mut Metadata, r: &Slot, a: usize, e: usize, bits: u8) {
    let pages = r.indices(a, e);
    meta.cover(pages.start, pages.end);
    r.pages().arm(pages.clone(), bits);
    PROT_BEGUN.fetch_add(1, SeqCst);
    let mut i = pages.start;
    let mut run = i;
    while i <= pages.end {
        let state = if i < pages.end {
            r.claim(i, NONE)
        } else {
            Err(NONE)
        };
        if state.is_ok() {
            i += 1;
            continue;
        }
        if i > run {
            change_protection(r.address(run), (i - run) * page(), READ);
            r.pages().arm(run..i, bits);
            for p in run..i {
                r.state(p).store(PROT, SeqCst);
            }
        }
        if state != Err(BUSY) || !r.wait(i) {
            i += 1;
        }
        run = i;
    }
    PROT_DONE.fetch_add(1, SeqCst);
}

impl Writer {
    fn flush(&mut self, lo: usize, hi: usize, bits: u8) {
        change_protection(lo, hi - lo, READ);
        if bits != 0 {
            for &(i, p) in &self.taken {
                slot(i).pages().arm(p..p + 1, bits);
            }
        }
        for (i, p) in self.taken.drain(..) {
            slot(i).state(p).store(PROT, SeqCst);
        }
    }
    fn protect(&mut self, a: usize, e: usize, bits: u8) {
        if let Some(i) = find(a, e)
            && self.meta[i].shared == 0
        {
            protect_range(&mut self.meta[i], slot(i), a, e, bits);
            return;
        }
        let lo = align(a);
        let hi = align(e - 1).saturating_add(page());
        self.collect(lo, hi);
        let shared = self.overlaps.iter().enumerate().any(|(j, &i)| {
            let r = slot(i);
            self.overlaps[j + 1..]
                .iter()
                .any(|&k| slot(k).overlaps(lo.max(r.base()), hi.min(r.end())))
        });
        if !shared {
            for &i in &self.overlaps {
                protect_range(&mut self.meta[i], slot(i), a, e, bits);
            }
            return;
        }
        // Every descriptor sharing a host page must be taken BUSY before
        // changing its protection. Otherwise a fault can miss a sibling.
        if bits != 0 {
            for &i in &self.overlaps {
                let r = slot(i);
                r.pages().arm(r.indices(lo, hi), bits);
            }
        }
        PROT_BEGUN.fetch_add(1, SeqCst);
        let mut run = None;
        for addr in (lo..hi).step_by(page()) {
            let n = self.taken.len();
            for &i in &self.overlaps {
                let r = slot(i);
                if addr < r.base() || addr >= r.end() {
                    continue;
                }
                let p = (addr - r.base()) >> SHIFT.load(Relaxed);
                loop {
                    match r.claim(p, NONE) {
                        Ok(()) => {
                            self.meta[i].cover(p, p + 1);
                            self.taken.push((i, p));
                            break;
                        }
                        Err(BUSY) if r.wait(p) => continue,
                        _ => break,
                    }
                }
            }
            if self.taken.len() != n {
                run.get_or_insert(addr);
            } else if let Some(start) = run.take() {
                self.flush(start, addr, bits);
            }
        }
        if let Some(start) = run {
            self.flush(start, hi, bits);
        }
        PROT_DONE.fetch_add(1, SeqCst);
    }
}
fn protect(a: usize, len: usize, bits: u8) {
    if let Some(e) = a.checked_add(len)
        && e > a
    {
        writer().protect(a, e, bits);
    }
}
#[unsafe(no_mangle)]
extern "C" fn nvn_dirty_protect(a: usize, len: usize) {
    protect(a, len, 0);
}
#[unsafe(no_mangle)]
extern "C" fn nvn_dirty_protect_sparse(a: usize, len: usize) {
    protect(a, len, SPARSE);
}
#[unsafe(no_mangle)]
extern "C" fn nvn_dirty_protect_shadow(a: usize, len: usize) {
    protect(a, len, SHADOW);
}

// Four independent xxHash64 lanes, matching the engine's page fingerprint.
// Do not create shared slices of guest memory, which can also be mapped by
// the GPU. The pool owner keeps each aligned page readable through close.
fn page_hash(addr: usize) -> u64 {
    const P1: u64 = 0x9e3779b185ebca87;
    const P2: u64 = 0xc2b2ae3d27d4eb4f;
    let mut lanes = [P1.wrapping_add(P2), P2, 0, P1.wrapping_neg()];
    for i in (0..page() / 8).step_by(4) {
        for (k, lane) in lanes.iter_mut().enumerate() {
            let v = unsafe { (addr as *const u64).add(i + k).read_volatile() };
            *lane = lane
                .wrapping_add(v.wrapping_mul(P2))
                .rotate_left(31)
                .wrapping_mul(P1);
        }
    }
    let mut h = lanes[0]
        .rotate_left(1)
        .wrapping_add(lanes[1].rotate_left(7))
        .wrapping_add(lanes[2].rotate_left(12))
        .wrapping_add(lanes[3].rotate_left(18));
    h = (h ^ (h >> 33)).wrapping_mul(P2);
    h = (h ^ (h >> 29)).wrapping_mul(P1);
    h ^ (h >> 32)
}

thread_local! {
    // The paired ABI opens and closes on the same replay thread. Retain
    // the guard, so other threads cannot retire pools or reprotect pages.
    static SESSION:Cell<Option<MutexGuard<'static,Writer>>>=const{Cell::new(None)};
}

#[unsafe(no_mangle)]
extern "C" fn nvn_dirty_open(a: usize, len: usize) {
    let mut guard = writer();
    let w = &mut *guard;
    let e = a.wrapping_add(len);
    w.opened.clear();
    w.collect(a, e);
    // Hash and claim all aliases first. Opening an earlier alias before
    // hashing the next could include an intervening write in that hash.
    for &i in &w.overlaps {
        let meta = &w.meta[i];
        if meta.first >= meta.limit {
            continue;
        }
        let r = slot(i);
        let indices = r.indices(a, e);
        for p in indices.start.max(meta.first)..indices.end.min(meta.limit) {
            let mut state = r.state(p).load(Acquire);
            if state == PROT {
                match r.claim(p, PROT) {
                    Ok(()) => w.opened.push(OpenPage {
                        slot: i,
                        p,
                        hash: 0,
                    }),
                    Err(s) => state = s,
                }
            }
            if state == BUSY {
                r.wait(p);
            }
        }
    }
    // No sibling descriptor can still release this page while we read it.
    for entry in &mut w.opened {
        entry.hash = page_hash(slot(entry.slot).address(entry.p));
    }
    let mut j = 0;
    while j < w.opened.len() {
        let first = &w.opened[j];
        let r = slot(first.slot);
        let start = j;
        j += 1;
        while j < w.opened.len()
            && w.opened[j].slot == first.slot
            && w.opened[j].p == first.p + (j - start)
        {
            j += 1;
        }
        change_protection(r.address(first.p), (j - start) * page(), READ | WRITE);
        for entry in &w.opened[start..j] {
            r.state(entry.p).store(OPEN, SeqCst);
        }
    }
    OPENED.fetch_add(w.opened.len() as u64, SeqCst);
    SESSION.with(|s| s.set(Some(guard)));
}
#[unsafe(no_mangle)]
extern "C" fn nvn_dirty_close() {
    let Some(mut w) = SESSION.with(Cell::take) else {
        return;
    };
    if w.opened.is_empty() {
        return;
    }
    PROT_BEGUN.fetch_add(1, SeqCst);
    // Claim all aliases before reprotecting. A pre-write may already have
    // consumed an OPEN page. Leave it writable and out of the close runs.
    w.opened.retain(|entry| {
        let r = slot(entry.slot);
        match r.claim(entry.p, OPEN) {
            Ok(()) => true,
            Err(BUSY) => {
                r.wait(entry.p);
                false
            }
            Err(_) => false,
        }
    });
    let mut j = 0;
    let mut changed = 0;
    while j < w.opened.len() {
        let first = &w.opened[j];
        let r = slot(first.slot);
        let start = j;
        while j < w.opened.len()
            && w.opened[j].slot == first.slot
            && w.opened[j].p == first.p + (j - start)
        {
            j += 1;
        }
        change_protection(r.address(first.p), (j - start) * page(), READ);
        for entry in &w.opened[start..j] {
            // Keep BUSY while reading and stamping. A concurrent release
            // must not unprotect the page or overtake the generation.
            if page_hash(r.address(entry.p)) != entry.hash {
                r.stamp(entry.p, false);
                changed += 1;
            }
        }
    }
    for entry in &w.opened {
        slot(entry.slot).state(entry.p).store(PROT, SeqCst);
    }
    PROT_DONE.fetch_add(1, SeqCst);
    CHANGED.fetch_add(changed, SeqCst);
    w.opened.clear();
}

#[unsafe(no_mangle)]
extern "C" fn nvn_dirty_gpu_written(a: usize, len: usize) {
    if len == 0 {
        return;
    }
    let e = a.saturating_add(len);
    let mut w = writer();
    w.collect(a, e);
    for &i in &w.overlaps {
        let r = slot(i);
        for p in r.indices(a, e) {
            // Preserve protection and watch bits for subsequent CPU writes.
            loop {
                match r.claim(p, PROT) {
                    Ok(()) => {
                        r.stamp(p, false);
                        r.state(p).store(PROT, SeqCst);
                    }
                    Err(BUSY) => {
                        if r.wait(p) {
                            continue;
                        }
                    }
                    Err(_) => r.stamp(p, false),
                }
                break;
            }
        }
    }
    drop(w);
    own_note();
}

#[unsafe(no_mangle)]
extern "C" fn nvn_dirty_tracked(a: usize, len: usize) -> i32 {
    let Some(e) = a.checked_add(len) else {
        return 0;
    };
    if find(a, e).is_some() {
        return 1;
    }
    if len == 0 {
        return 0;
    }
    let mut cur = a;
    while cur < e {
        let Some(pin) = prefix(cur, e) else {
            return 0;
        };
        cur = pin.0.end();
    }
    1
}
#[unsafe(no_mangle)]
extern "C" fn nvn_dirty_span(a: usize, len: usize) -> Handle {
    if len != 0
        && let Some(e) = a.checked_add(len)
        && let Some(i) = find(a, e)
    {
        return slot(i);
    }
    null()
}
#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_dirty_span_gen(span: Handle) -> u64 {
    unsafe { span.as_ref() }.map_or(0, |r| {
        r.version.load(SeqCst).wrapping_add(TOUCHES.load(SeqCst))
    })
}
fn dirty(pin: &Pin<'_>, lo: usize, hi: usize, stamp: u64) -> bool {
    let r = pin.0;
    if stamp < r.born.load(Relaxed) {
        return true;
    }
    if stamp >= r.max_gen.load(Acquire) {
        return false;
    }
    let words = &r.pages().generations[r.indices(lo, hi)];
    // SAFETY: pin keeps the entire requested subrange stable.
    unsafe { feo_dirty_any(words.as_ptr(), words.len(), stamp) != 0 }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_dirty_since_cached(
    span: *mut Handle,
    a: usize,
    len: usize,
    stamp: u64,
) -> i32 {
    if len == 0 {
        return 0;
    }
    let Some(e) = a.checked_add(len) else {
        return 1;
    };
    let kept = unsafe { &mut *span };
    if let Some(pin) = pin_span(*kept, a, e) {
        *kept = pin.0;
        return dirty(&pin, a, e, stamp).into();
    }
    let mut cur = a;
    while cur < e {
        let Some(pin) = prefix(cur, e) else {
            *kept = null();
            return 1;
        };
        *kept = pin.0;
        let next = pin.0.end().min(e);
        if dirty(&pin, cur, next, stamp) {
            return 1;
        }
        cur = next;
    }
    0
}
#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_dirty_since_span(
    mut span: Handle,
    a: usize,
    len: usize,
    stamp: u64,
) -> i32 {
    unsafe { nvn_dirty_since_cached(&mut span, a, len, stamp) }
}
#[unsafe(no_mangle)]
extern "C" fn nvn_dirty_since(a: usize, len: usize, stamp: u64) -> i32 {
    unsafe { nvn_dirty_since_span(null(), a, len, stamp) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_dirty_since_except(
    span: Handle,
    a: usize,
    len: usize,
    stamp: u64,
    ex: *const [usize; 2],
    nex: i32,
    first: *mut usize,
) -> usize {
    if len == 0 {
        return 0;
    }
    let Some(e) = a.checked_add(len) else {
        return usize::MAX;
    };
    let Some(pin) = pin_span(span, a, e) else {
        return usize::MAX;
    };
    let r = pin.0;
    let before = stamp < r.born.load(Relaxed);
    if !before && stamp >= r.max_gen.load(Acquire) {
        return 0;
    }
    let words = &r.pages().generations[r.indices(a, e)];
    // SAFETY: pin protects the subrange, caller supplies nex pairs and
    // an optional exclusive output, as specified by nvn_dirty.h.
    unsafe {
        feo_dirty_count(
            if before { null() } else { words.as_ptr() },
            words.len(),
            stamp,
            a,
            page(),
            ex,
            nex,
            first,
        )
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_dirty_log_take(cursor: *mut u64, pages: *mut usize, max: usize) -> i32 {
    unsafe { LOG.take(cursor, pages, max) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_dirty_sparse_log_take(
    cursor: *mut u64,
    pages: *mut usize,
    max: usize,
) -> i32 {
    unsafe { SPARSE_LOG.take(cursor, pages, max) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_dirty_add_take(
    cursor: *mut u64,
    ranges: *mut [usize; 2],
    max: usize,
) -> i32 {
    let cur = unsafe { *cursor };
    if cur == ADD_HEAD.load(Acquire) {
        return 0;
    }
    let w = writer();
    let head = ADD_HEAD.load(Acquire);
    unsafe {
        *cursor = head;
    }
    if head < cur || head - cur > max.min(ADD_ENTRIES) as u64 {
        return -1;
    }
    for k in cur..head {
        unsafe {
            ranges
                .add((k - cur) as usize)
                .write(w.added[k as usize % ADD_ENTRIES]);
        }
    }
    (head - cur) as i32
}
#[unsafe(no_mangle)]
extern "C" fn nvn_dirty_own_thread() {
    OWN.store(unsafe { pthread_self() }, SeqCst);
}
#[unsafe(no_mangle)]
extern "C" fn nvn_dirty_touch() {
    NOW.fetch_add(1, SeqCst);
    TOUCHES.fetch_add(1, SeqCst);
}
#[unsafe(no_mangle)]
extern "C" fn nvn_dirty_note_sparse_write() {
    SPARSE_WRITES.fetch_add(1, SeqCst);
}
#[unsafe(no_mangle)]
extern "C" fn nvn_dirty_log_now() -> u64 {
    LOG.head.load(Acquire)
}
#[unsafe(no_mangle)]
extern "C" fn nvn_dirty_sparse_log_now() -> u64 {
    SPARSE_LOG.head.load(Acquire)
}
#[unsafe(no_mangle)]
extern "C" fn nvn_dirty_adds() -> u64 {
    ADDS.load(Acquire)
}
#[unsafe(no_mangle)]
extern "C" fn nvn_dirty_own_writes() -> u64 {
    OWN_WRITES.load(SeqCst)
}
#[unsafe(no_mangle)]
extern "C" fn nvn_dirty_sparse_writes() -> u64 {
    SPARSE_WRITES.load(SeqCst)
}
#[unsafe(no_mangle)]
extern "C" fn nvn_dirty_sparse_phys_writes() -> u64 {
    PHYS_WRITES.load(SeqCst)
}
#[unsafe(no_mangle)]
extern "C" fn nvn_dirty_shadow_writes() -> u64 {
    SHADOW_WRITES.load(SeqCst)
}
#[unsafe(no_mangle)]
extern "C" fn nvn_dirty_now() -> u64 {
    NOW.load(SeqCst)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_dirty_stat(live: *mut i32, peak: *mut i32, cap: *mut i32) {
    unsafe {
        *live = LIVE.load(SeqCst) as i32;
        *peak = PEAK.load(SeqCst) as i32;
        *cap = CAP as i32;
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_dirty_slot_stats(live: *mut i32, used: *mut i32, adds: *mut u64) {
    let n = USED.load(SeqCst);
    let active = (0..n).filter(|&i| slot(i).live.load(Acquire)).count();
    unsafe {
        *live = active as i32;
        *used = n as i32;
        *adds = ADDS.load(SeqCst);
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_dirty_open_stats(opened: *mut u64, changed: *mut u64) {
    unsafe {
        *opened = OPENED.load(SeqCst);
        *changed = CHANGED.load(SeqCst);
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_dirty_stats(faults: *mut u64, preps: *mut u64) {
    unsafe {
        *faults = FAULTS.load(SeqCst);
        *preps = PREPS.load(SeqCst);
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_dirty_mp_stats(calls: *mut u64, pages: *mut u64, ns: *mut u64) {
    unsafe {
        *calls = MP_CALLS.load(SeqCst);
        *pages = MP_PAGES.load(SeqCst);
        *ns = nanos(MP_TICKS.load(SeqCst));
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_dirty_describe(a: usize, span: Handle, out: *mut c_char, n: usize) {
    use std::fmt::Write;
    if n == 0 {
        return;
    }
    // The caller may pass uninitialized storage. Reserve the terminator
    // and avoid forming references to bytes we haven't written.
    struct Output {
        next: *mut u8,
        left: usize,
    }
    impl Write for Output {
        fn write_str(&mut self, text: &str) -> std::fmt::Result {
            let count = self.left.min(text.len());
            // SAFETY: left bounds the remaining storage supplied by C.
            unsafe {
                self.next.copy_from_nonoverlapping(text.as_ptr(), count);
                self.next = self.next.add(count);
            }
            self.left -= count;
            Ok(())
        }
    }
    let mut dst = Output {
        next: out.cast(),
        left: n - 1,
    };
    let mut found = false;
    for i in 0..USED.load(SeqCst) {
        if dst.left == 0 {
            break;
        }
        let r = slot(i);
        if a < r.base() || a >= r.end() {
            continue;
        }
        let Some(_pin) = r.pin() else {
            continue;
        };
        if a < r.base() || a >= r.end() {
            continue;
        }
        let p = (a - r.base()) >> SHIFT.load(Relaxed);
        let state = match r.state(p).load(SeqCst) {
            NONE => "none",
            PROT => "prot",
            BUSY => "busy",
            OPEN => "open",
            _ => "?",
        };
        let generation = r.pages().generations[p].load(SeqCst);
        let born = r.born.load(SeqCst);
        let kept = if ptr::eq(span, r) { " (kept)" } else { "" };
        let sep = if found { "; " } else { "" };
        let mem = r.mem.load(Relaxed);
        let prefix = if mem == 0 { "" } else { "0x" };
        let _ = write!(
            dst,
            "{sep}slot {i} pool {prefix}{mem:x}{kept} {state} gen {generation} born {born}"
        );
        found = true;
    }
    if !found {
        let _ = dst.write_str("no live range");
    }
    if let Some(info) = kernel(a) {
        let read = if info[0] & READ != 0 { "r" } else { "-" };
        let write = if info[0] & WRITE != 0 { "w" } else { "-" };
        let shared = if info[3] != 0 { " shared" } else { "" };
        let reserved = if info[4] != 0 { " reserved" } else { "" };
        let _ = write!(dst, "; kernel: {read}{write}{shared}{reserved}");
    } else {
        let _ = dst.write_str("; kernel: not mapped");
    }
    unsafe {
        dst.next.write(0);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nvn_dirty_teardown() {
    let mut w = writer();
    EPOCH.fetch_add(1, SeqCst);
    let n = USED.swap(0, SeqCst);
    for i in 0..n {
        let r = slot(i);
        r.live.store(false, SeqCst);
        while r.pins.load(Acquire) != 0 {
            unsafe {
                sched_yield();
            }
        }
        let p = r.pages.swap(null_mut(), Relaxed);
        // SAFETY: each used slot owns exactly one Pages, regardless of
        // how often it was registered and retired in this session.
        unsafe {
            drop(Box::from_raw(p));
        }
    }
    // SAFETY: host teardown is quiescent. Every level, chunk and block
    // was leaked once on publication and detached here before freeing.
    for level in &DIRECTORY {
        let p = level.swap(null_mut(), AcqRel);
        if p.is_null() {
            continue;
        }
        let entries = unsafe { Box::from_raw(ptr::slice_from_raw_parts_mut(p, L1)) };
        for head in &entries {
            let mut c = head.load(Relaxed);
            while !c.is_null() {
                let chunk = unsafe { Box::from_raw(c) };
                c = chunk.next.load(Relaxed);
            }
        }
    }
    for v in &LARGE {
        v.store(0, Relaxed);
    }
    N_LARGE.store(0, Relaxed);
    FALLBACK.store(0, Relaxed);
    for block in &TABLE {
        let p = block.swap(null_mut(), SeqCst);
        if !p.is_null() {
            unsafe {
                drop(Box::from_raw(ptr::slice_from_raw_parts_mut(p, BLOCK)));
            }
        }
    }
    *w = Writer::new();
    LOG.reset();
    SPARSE_LOG.reset();
    ADD_HEAD.store(0, Relaxed);
    LIVE.store(0, SeqCst);
    PEAK.store(0, SeqCst);
    BUSY_LOGGED.store(false, SeqCst);
    OWN.store(null_mut(), SeqCst);
    // The process-wide clock, touches, registration count, faults,
    // pre-writes and mprotect totals deliberately survive each session.
    for counter in [
        &OPENED,
        &CHANGED,
        &MP_BEGUN,
        &MP_DONE,
        &PROT_BEGUN,
        &PROT_DONE,
        &OWN_WRITES,
        &SPARSE_WRITES,
        &PHYS_WRITES,
        &SHADOW_WRITES,
    ] {
        counter.store(0, SeqCst);
    }
    EPOCH.fetch_add(1, SeqCst);
}
