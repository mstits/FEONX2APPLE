// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! SDK address-region observers and the DM_REGIONS snapshot. The allocator
//! gates adjust reservations only when the requested layout cannot fit or
//! the profile or diagnostic environment specifies a different budget.
use crate::{
    profile::Game,
    svc::{bg_sleep, mem_init, svc_alias_range, with_alias},
};
use std::{
    cell::Cell,
    ffi::{CStr, OsString, c_char, c_void},
    fs::{File, rename},
    io::{self, BufWriter, Write},
    mem::{MaybeUninit, offset_of},
    ptr,
    sync::{
        Mutex,
        atomic::{
            AtomicBool, AtomicI32, AtomicU64,
            Ordering::{Acquire, Relaxed, Release, SeqCst},
        },
    },
};

type Observer = unsafe extern "C" fn(*mut u64, i32);
type Text = *const c_char;

#[repr(C)]
struct Module {
    name: [c_char; 16],
    _dir: MaybeUninit<usize>,
    base: usize,
}
const _: () = assert!(offset_of!(Module, base) == 24);

unsafe extern "C" {
    fn dm_game_cur() -> *const Game;
    fn dm_log(format: Text, ...);
    fn gate_obs_set(id: i32, callback: Option<Observer>);
    fn module_of(address: *const c_void) -> *mut c_void;
    fn getpagesize() -> i32;
    fn snprintf(out: *mut c_char, cap: usize, format: Text, ...) -> i32;
    static mach_task_self_: u32;
    fn vm_read_overwrite(task: u32, address: usize, len: usize, out: usize, got: *mut usize)
    -> i32;
}

#[derive(Clone, Copy)]
struct Region {
    off: u64,
    size: u64,
    via: u64,
    who: [c_char; 40],
}
const EMPTY: Region = Region {
    off: 0,
    size: 0,
    via: 0,
    who: [0; 40],
};
thread_local! {
    static REQUEST: Cell<Region> = const { Cell::new(EMPTY) };
}

static REGIONS: Mutex<Vec<Region>> = Mutex::new(Vec::new());
static OOM_REPORTED: AtomicBool = AtomicBool::new(false);
static SNOWDROP_PAGES: AtomicU64 = AtomicU64::new(POOL >> 16);
static MONOLITH_CALLS: AtomicI32 = AtomicI32::new(0);
static MONOLITH_RESERVED: AtomicU64 = AtomicU64::new(0);
static RE_VA: AtomicU64 = AtomicU64::new(0);
static RE_GPU: AtomicU64 = AtomicU64::new(0);

const GIB: u64 = 1 << 30;
const POOL: u64 = 4 * GIB;
const ALIGN_MASK: u64 = !((32 << 20) - 1);
const LATER: u64 = 256 << 20;

fn gb(n: u64) -> f64 {
    n as f64 / GIB as f64
}

// Called after all guest execution and sampling threads have stopped.
pub(crate) fn region_table_clear() {
    *REGIONS.lock().unwrap() = Vec::new();
    RE_VA.store(0, Relaxed);
    RE_GPU.store(0, Relaxed);
    MONOLITH_CALLS.store(0, SeqCst);
    MONOLITH_RESERVED.store(0, SeqCst);
    SNOWDROP_PAGES.store(POOL >> 16, SeqCst);
    REQUEST.set(EMPTY);
}

fn alias() -> (u64, u64) {
    let (mut base, mut len) = (ptr::null_mut(), 0);
    unsafe { svc_alias_range(&mut base, &mut len) };
    (base.addr() as u64, len as u64)
}

// entry.S saves the gate block's stack pointer at regs[99]. That block's
// x30 is the guest caller. Older frames may lie on a host stack, so read
// through Mach rather than dereferencing an unchecked guest frame pointer.
unsafe fn guest_caller(r: *const u64) -> Region {
    let mut req = EMPTY;
    let mut frame = [0u64; 2];
    let mut got = 0;
    unsafe {
        req.size = *r.add(2);
        let mut lr = (*r.add(99) as *const u64).add(1).read();
        let mut fp = *r.add(29) as usize;
        let mut module = module_of(lr as _).cast::<Module>();
        for _ in 0..32 {
            if module.is_null() || CStr::from_ptr((*module).name.as_ptr()) != c"sdk" {
                break;
            }
            req.via = lr.wrapping_sub((*module).base as u64);
            if fp == 0
                || !fp.is_multiple_of(16)
                || vm_read_overwrite(mach_task_self_, fp, 16, frame.as_mut_ptr().addr(), &mut got)
                    != 0
                || got != 16
            {
                break;
            }
            fp = frame[0] as usize;
            lr = frame[1];
            module = module_of(lr as _).cast();
        }
        let buf = req.who.as_mut_ptr();
        if module.is_null() {
            snprintf(buf, req.who.len(), c"%#llx".as_ptr(), lr);
        } else {
            snprintf(
                buf,
                req.who.len(),
                c"%s+%#llx".as_ptr(),
                (*module).name.as_ptr(),
                lr.wrapping_sub((*module).base as u64),
            );
        }
    }
    req
}

unsafe extern "C" fn region_ask(r: *mut u64, _: i32) {
    REQUEST.set(unsafe { guest_caller(r) });
}

unsafe extern "C" fn region_got(r: *mut u64, param: i32) {
    mem_init();
    let (base, cap) = alias();
    if !(0..31).contains(&param) {
        return;
    }
    let addr = unsafe { *r.add(param as usize) };
    if addr < base || addr - base >= cap {
        return;
    }
    let region = Region {
        off: addr - base,
        ..REQUEST.get()
    };
    let mut table = REGIONS.lock().unwrap();
    let count = table.len();
    let full = count == table.capacity() && table.try_reserve(256).is_err();
    if !full {
        table.push(region);
    }
    drop(table);
    if full && !OOM_REPORTED.swap(true, SeqCst) {
        unsafe {
            dm_log(c"[dm] [RED] address region table: out of memory at %d regions, later ones are not in it".as_ptr(), count as i32)
        };
    }
    if region.size >= 256 << 20 {
        unsafe {
            dm_log(
                c"[dm] [mem] address region %.2f GB at alias +%.2f GB, returning to %s".as_ptr(),
                gb(region.size),
                gb(region.off),
                region.who.as_ptr(),
            );
        }
    }
}

unsafe extern "C" fn region_free(r: *mut u64, _: i32) {
    let off = unsafe { *r.add(1) }.wrapping_sub(alias().0);
    let mut table = REGIONS.lock().unwrap();
    if let Some(i) = table.iter().position(|v| v.off == off) {
        table.swap_remove(i);
    }
}

// Keep the SDK node area (62 MiB minimum) and 256 MiB for later requests.
// The engine reservations are aligned down in 32 MiB steps.
fn alias_room() -> u64 {
    mem_init();
    let cap = alias().1;
    let reach = REGIONS
        .lock()
        .unwrap()
        .iter()
        .fold(62 << 20, |end, r| end.max(r.off.wrapping_add(r.size)));
    cap.saturating_sub(reach.wrapping_add(LATER)) & ALIGN_MASK
}

unsafe extern "C" fn stdalloc_init(r: *mut u64, _: i32) {
    if unsafe { *r.add(1) } != 0 {
        return;
    }
    let profile = unsafe { (*dm_game_cur()).stdalloc_cap };
    let (cap, why) = if profile != 0 {
        (profile, c"the profile's stdalloc_cap")
    } else {
        (
            alias_room(),
            c"what the alias region has room for (the profile key stdalloc_cap sets it)",
        )
    };
    let size = unsafe { *r.add(2) };
    if cap != 0 && size > cap {
        unsafe {
            let caller = guest_caller(r);
            dm_log(c"[dm] [mem] StandardAllocator::Initialize(nullptr, %.2f GB) returning to %s: %.2f GB of address space, %s".as_ptr(),
                gb(size), caller.who.as_ptr(), gb(cap), why.as_ptr());
            *r.add(2) = cap;
        }
    }
}

unsafe extern "C" fn ue_region(r: *mut u64, param: i32) {
    if !(1..=28).contains(&param) || param == 18 {
        return;
    }
    let cap = alias_room();
    unsafe {
        let size = *r.add(param as usize);
        if cap != 0 && size > cap {
            dm_log(c"[dm] [mem] Unreal's engine region: %.2f GB asked, %.2f GB of address space, what the alias region has room for".as_ptr(), gb(size), gb(cap));
            *r.add(param as usize) = cap;
            *r.add(1) = cap;
        }
    }
}

fn force_compact() -> bool {
    std::env::var_os("DM_KEEP_ALIAS_CUTS").is_some_and(|v| !v.is_empty() && v != "0")
}

fn suffix(forced: bool) -> Text {
    if forced { c", DM_KEEP_ALIAS_CUTS" } else { c"" }.as_ptr()
}

unsafe extern "C" fn snowdrop_pools(r: *mut u64, param: i32) {
    let param = param as u32;
    let (xs, xb) = (param & 31, (param >> 5) & 31);
    let field = ((param >> 10) as usize) << 3;
    if !(19..=28).contains(&xs) || !(19..=28).contains(&xb) {
        unsafe {
            dm_log(
                c"[dm] FATAL OBS_SNOWDROP_POOLS bad registers xs=%u xb=%u".as_ptr(),
                xs,
                xb,
            )
        };
        std::process::abort()
    }
    let forced = force_compact();
    let room = alias_room();
    let (total, large) = if !forced && room >= 3 * POOL {
        unsafe {
            dm_log(c"[dm] [mem] Snowdrop three-pool allocator: keeping native 12.00 GB (4 + 4 + 4 GB; %.2f GB alias room)".as_ptr(), gb(room))
        };
        (3 * POOL, POOL)
    } else {
        // At this constructor gate xS addresses a live object. The packed
        // offset names three adjacent size fields, small pool first.
        let sizes = unsafe {
            (*r.add(xs as usize) as *mut u8)
                .add(field)
                .cast::<[u64; 3]>()
        };
        let old = unsafe { sizes.read_unaligned() };
        if old != [POOL; 3] {
            unsafe {
                dm_log(c"[dm] [RED] [mem] Snowdrop three-pool allocator fields at +%#zx do not hold 4 GB (%#llx %#llx %#llx); keeping native 12.00 GB".as_ptr(), field, old[0], old[1], old[2])
            };
            (3 * POOL, POOL)
        } else {
            let game = unsafe { &*dm_game_cur() };
            let (large, medium, small) =
                (game.snowdrop_large, game.snowdrop_512k, game.snowdrop_64k);
            let total = large.wrapping_add(medium).wrapping_add(small);
            unsafe {
                sizes.write_unaligned([small, medium, large]);
                dm_log(c"[dm] [mem] Snowdrop three-pool allocator: %.2f GB (large %llu MB, 512 KB %llu MB, 64 KB %llu MB; %.2f GB alias room%s)".as_ptr(),
                    gb(total), large >> 20, medium >> 20, small >> 20, gb(room), suffix(forced));
            }
            (total, large)
        }
    };
    unsafe {
        *r = total;
        *r.add(xb as usize) = total;
    }
    SNOWDROP_PAGES.store(large >> 16, SeqCst);
}

unsafe extern "C" fn snowdrop_pages(r: *mut u64, _: i32) {
    unsafe { *r.add(5) = SNOWDROP_PAGES.load(SeqCst) };
}

unsafe extern "C" fn monolith_region(r: *mut u64, param: i32) {
    const ORIGINAL: u64 = 60 * GIB;
    const FIRST_ARENA: u64 = 4 * GIB + (128 << 10);
    let total = param.max(1);
    let idx = MONOLITH_CALLS.fetch_add(1, SeqCst);
    let remaining = total.saturating_sub(idx).max(1) as u64;
    let mut room = alias_room();
    // Without SDK region observations, account for earlier containers here.
    if idx > 0 && REGIONS.lock().unwrap().is_empty() {
        room = room.saturating_sub(MONOLITH_RESERVED.load(SeqCst)) & ALIGN_MASK;
    }
    let cap = ((room / remaining) & ALIGN_MASK).min(ORIGINAL);
    unsafe {
        *r = if cap == 0 { ORIGINAL } else { cap };
        if cap != 0 {
            MONOLITH_RESERVED.fetch_add(cap, SeqCst);
        }
        if cap == ORIGINAL {
            dm_log(c"[dm] [mem] Monolith allocator region: keeping native 60.00 GB (container %d/%d, %.2f GB alias room)".as_ptr(),
                idx.wrapping_add(1), total, gb(room));
            return;
        }
        if cap <= FIRST_ARENA + LATER {
            dm_log(c"[dm] [RED] [mem] Monolith allocator region: %.2f GB alias room (%d container%s -> %.2f GB each) leaves too little room beyond the 4.00 GB first arena (requires increased-memory-limit on iOS or a larger DM_ALIAS_SIZE)".as_ptr(),
                gb(room), total, if total == 1 { c"" } else { c"s" }.as_ptr(), gb(cap));
        } else if cap <= (*dm_game_cur()).app_pool {
            dm_log(c"[dm] [RED] [mem] Monolith allocator region: %.2f GB does not exceed the %.2f GB application pool (the startup physical-memory probe needs more alias room)".as_ptr(),
                gb(cap), gb((*dm_game_cur()).app_pool));
        }
        if cap != 0 {
            dm_log(c"[dm] [mem] Monolith allocator region: 60.00 GB asked -> %.2f GB of address space (container %d/%d, %.2f GB alias room)".as_ptr(),
                gb(cap), idx.wrapping_add(1), total, gb(room));
        }
    }
}

const NATIVE: (u64, u64) = (32 * GIB, 16 * GIB);
const COMPACT: (u64, u64) = (0x5000_0000, 0xb000_0000);

fn re_limits(room: u64, forced: bool, pool: u64) -> (u64, u64) {
    let bound = if pool == 0 {
        NATIVE.1
    } else {
        pool.min(NATIVE.1)
    };
    if !forced && room >= NATIVE.0 + bound {
        return NATIVE;
    }
    if forced || room <= 0x1_0800_0000 {
        return COMPACT;
    }
    // GPU share in 4 MiB steps. When the pool fits in that share, the
    // original GPU ceiling can stand and the VA gets the entire remainder.
    let share = ((room * 7 / 15) & !0x3f_ffff).max(COMPACT.1);
    let gpu = if share >= bound { NATIVE.1 } else { share };
    let va = room.saturating_sub(share.min(bound)) & ALIGN_MASK;
    (va.clamp(COMPACT.0, NATIVE.0), gpu)
}

// A nonzero VA publishes both budgets to subsequent GPU budget queries.
fn re_cached() -> Option<(u64, u64)> {
    let va = RE_VA.load(Acquire);
    (va != 0).then(|| (va, RE_GPU.load(Relaxed)))
}

fn re_budget() -> (u64, u64) {
    if let Some(pair) = re_cached() {
        return pair;
    }
    let forced = force_compact();
    let room = alias_room();
    let pair = re_limits(room, forced, unsafe { (*dm_game_cur()).app_pool });
    // Several gates can race to query the GPU and VA budgets. Publish both
    // together exactly once, before the first reservation changes the room.
    {
        let _guard = REGIONS.lock().unwrap();
        if let Some(existing) = re_cached() {
            return existing;
        }
        RE_GPU.store(pair.1, Relaxed);
        RE_VA.store(pair.0, Release);
    }
    unsafe {
        if pair == NATIVE {
            dm_log(c"[dm] [mem] RE Engine Switch 2 allocator: keeping native 32.00 GB VA and 16.00 GB GPU cap (%.2f GB alias room)".as_ptr(), gb(room));
        } else {
            dm_log(c"[dm] [mem] RE Engine Switch 2 allocator: %.2f GB VA and %.2f GB GPU cap (%.2f GB alias room%s)".as_ptr(),
                   gb(pair.0), gb(pair.1), gb(room), suffix(forced));
        }
    }
    pair
}

unsafe extern "C" fn re_engine_region(r: *mut u64, param: i32) {
    let reg = param & 31;
    if reg > 28 || reg == 18 {
        unsafe {
            dm_log(
                c"[dm] FATAL OBS_RE_ENGINE_REGION bad register x%u".as_ptr(),
                reg as u32,
            )
        };
        std::process::abort()
    }
    let (va, gpu) = re_budget();
    unsafe { *r.add(reg as usize) = if param & 32 != 0 { gpu } else { va } };
}

// Invoked once by host_entry before loading guest modules. dm.h OBS_* IDs.
#[unsafe(no_mangle)]
pub(crate) extern "C" fn feo_regions_init() {
    let observers: [(i32, Observer); 9] = [
        (22, region_ask),
        (23, region_got),
        (24, region_free),
        (25, stdalloc_init),
        (26, ue_region),
        (27, snowdrop_pools),
        (28, snowdrop_pages),
        (29, monolith_region),
        (30, re_engine_region),
    ];
    for (id, observer) in observers {
        unsafe { gate_obs_set(id, Some(observer)) };
    }
}

// Count whole words with popcount. Long reservations cover millions of
// guest pages, and a physical mapping needs this same lock.
fn mapped_pages(bits: &[u64], lo: usize, hi: usize) -> u64 {
    if lo >= hi {
        return 0;
    }
    let end = (hi - 1) / 64;
    let start = lo / 64;
    let left = u64::MAX << (lo % 64);
    let right = u64::MAX >> (63 - (hi - 1) % 64);
    if start == end {
        return u64::from((bits[start] & left & right).count_ones());
    }
    let middle: u64 = bits[start + 1..end]
        .iter()
        .map(|w| u64::from(w.count_ones()))
        .sum();
    middle + u64::from((bits[start] & left).count_ones() + (bits[end] & right).count_ones())
}

// Find the first and last exposed host pages by scanning inwards, without
// visiting each set bit of the (usually dense) interior.
fn exposed_pages(bits: &[u64], lo: usize, hi: usize) -> Option<(usize, usize)> {
    if lo >= hi {
        return None;
    }
    let words = lo / 64..=(hi - 1) / 64;
    let get = |i: usize| {
        let mut w = bits[i];
        if i == lo / 64 {
            w &= u64::MAX << (lo % 64);
        }
        if i == (hi - 1) / 64 {
            w &= u64::MAX >> (63 - (hi - 1) % 64);
        }
        (w != 0).then_some((i * 64, w))
    };
    let (a, x) = words.clone().find_map(get)?;
    let (b, y) = words.rev().find_map(get)?;
    Some((
        a + x.trailing_zeros() as usize,
        b + 64 - y.leading_zeros() as usize,
    ))
}

// Match printf("%#llx"), including its unprefixed zero.
struct Hex(u64);
impl std::fmt::Display for Hex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.0 == 0 {
            f.write_str("0")
        } else {
            write!(f, "{:#x}", self.0)
        }
    }
}

#[derive(Clone, Copy)]
struct Row {
    region: Region,
    mapped: u64,
    opened: Option<(usize, usize)>,
}

fn snapshot(output: impl Write, page: usize) -> io::Result<()> {
    let mut rows = Vec::new();
    {
        let table = REGIONS.lock().unwrap();
        if rows.try_reserve_exact(table.len()).is_ok() {
            rows.extend(table.iter().map(|&region| Row {
                region,
                mapped: 0,
                opened: None,
            }));
        }
    }
    let cap = with_alias(|_, cap, mapped, exposed| {
        if mapped.is_empty() || exposed.is_empty() {
            rows.clear();
            return cap;
        }
        for row in &mut rows {
            let lo = row.region.off as usize;
            let hi = lo.wrapping_add(row.region.size as usize).min(cap);
            row.mapped = mapped_pages(mapped, lo >> 12, hi >> 12) << 12;
            row.opened = exposed_pages(exposed, lo / page, hi.div_ceil(page))
                .map(|(first, end)| ((first * page).saturating_sub(lo), end * page - lo));
        }
        cap
    });
    let mut out = BufWriter::new(output);
    writeln!(
        out,
        "# alias region {}; offset\tsize\treturns to\tmapped\tfirst opened\tend of the last opened (region-relative; - = none)\tvia (sdk offset)",
        Hex(cap as u64)
    )?;
    for row in rows {
        let r = row.region;
        write!(out, "{}\t{}\t", Hex(r.off), Hex(r.size))?;
        out.write_all(unsafe { CStr::from_ptr(r.who.as_ptr()) }.to_bytes())?;
        write!(out, "\t{}\t", Hex(row.mapped))?;
        if let Some((first, end)) = row.opened {
            write!(out, "{}\t{}", Hex(first as u64), Hex(end as u64))?;
        } else {
            out.write_all(b"-\t-")?;
        }
        writeln!(out, "\t{}", Hex(r.via))?;
    }
    out.flush()
}

pub(crate) fn regions_thread(path: OsString) {
    let mut partial = path.clone();
    partial.push(".partial");
    let page = unsafe { getpagesize() } as usize;
    while !bg_sleep(0) {
        if let Ok(file) = File::create(&partial)
            && snapshot(file, page).is_ok()
        {
            let _ = rename(&partial, &path);
        }
        if bg_sleep(2) {
            break;
        }
    }
}
