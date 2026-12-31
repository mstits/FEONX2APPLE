//! macOS memory and per-thread CPU diagnostics, derived from nxnative
//! host/memstat.m (see LICENSE and NOTICE). The crash census uses fixed
//! stack storage and the host's FILE stream, independent of the samplers.
use core::{
    ffi::{CStr, c_char, c_void},
    ptr,
    sync::atomic::{AtomicBool, Ordering},
};
use std::{
    collections::{HashMap, HashSet},
    ffi::CString,
    sync::Mutex,
    thread,
    time::Duration,
};

type Ptr = *mut c_void;
type Text = *const c_char;
type Port = u32;

#[link(name = "Metal", kind = "framework")]
unsafe extern "C" {
    fn MTLCreateSystemDefaultDevice() -> Ptr;
}

#[link(name = "objc")]
unsafe extern "C" {
    fn sel_registerName(name: Text) -> Ptr;
    fn objc_msgSend();
    fn objc_autoreleasePoolPush() -> Ptr;
    fn objc_autoreleasePoolPop(pool: Ptr);
}

unsafe extern "C" {
    fn now_ns() -> u64;
    fn dm_log(format: Text, ...);
    fn svc_guest_range(base: *mut *mut u8, size: *mut usize);
    static mut g_mod: *const Module;
    static mut g_nmod: i32;
    fn thr_name_of(pt: Ptr, name: *mut c_char, cap: usize) -> i32;

    fn fopen(path: Text, mode: Text) -> Ptr;
    fn fclose(file: Ptr) -> i32;
    fn fflush(file: Ptr) -> i32;
    fn fprintf(file: Ptr, format: Text, ...) -> i32;
    fn snprintf(out: *mut c_char, cap: usize, format: Text, ...) -> i32;

    static mach_task_self_: Port;
    static vm_page_size: u64;
    #[cfg_attr(test, link_name = "fixture_task_info")]
    fn task_info(task: Port, flavor: i32, out: *mut VmInfo, count: *mut u32) -> i32;
    #[cfg_attr(test, link_name = "fixture_vm_region_recurse_64")]
    fn vm_region_recurse_64(
        task: Port,
        address: *mut u64,
        size: *mut u64,
        depth: *mut u32,
        out: *mut Region,
        count: *mut u32,
    ) -> i32;
    #[cfg_attr(test, link_name = "fixture_task_threads")]
    fn task_threads(task: Port, threads: *mut *mut Port, count: *mut u32) -> i32;
    #[cfg_attr(test, link_name = "fixture_mach_port_deallocate")]
    fn mach_port_deallocate(task: Port, port: Port) -> i32;
    #[cfg_attr(test, link_name = "fixture_vm_deallocate")]
    fn vm_deallocate(task: Port, address: usize, size: usize) -> i32;
    #[cfg_attr(test, link_name = "fixture_thread_info")]
    fn thread_info(thread: Port, flavor: i32, info: Ptr, count: *mut u32) -> i32;
    #[cfg_attr(test, link_name = "fixture_pthread_from_mach_thread_np")]
    fn pthread_from_mach_thread_np(thread: Port) -> Ptr;
}

// Only the immutable image span of the pinned dm.h module_t is accessed.
#[repr(C)]
struct Module {
    name_and_path: [u64; 3],
    base: u64,
    size: u64,
    rest: [u64; 322],
}

// Darwin mach/task_info.h and mach/vm_region.h use 4-byte packing.
// Every count passed to MIG is in 32-bit words. Unused tails and fields
// added in later flavors stay zero when the kernel returns fewer words.
#[repr(C, packed(4))]
#[derive(Default)]
struct VmInfo {
    reserved: [u64; 6],
    internal: u64,
    other: [u64; 8],
    compressed: u64,
    history: [u64; 2],
    footprint: u64,
    min: u64,
    max: u64,
    ledgers: [i64; 13],
    graphics: i64,
    graphics_compressed: i64,
    additional: [i64; 6],
    remaining: u64,
    tail: [u32; 7],
}

#[repr(C, packed(4))]
#[derive(Default)]
struct Region {
    protection: u32,
    reserved: [u32; 2],
    offset: u64,
    tag: u32,
    resident: u32,
    shared: u32,
    swapped: u32,
    dirty: u32,
    refs: u32,
    shadow: u16,
    external: u8,
    share_mode: u8,
    submap: u32,
    behavior: u32,
    object: u32,
    tail: [u32; 6],
}

#[repr(C)]
struct ThreadInfo {
    user: u64,
    system: u64,
    reserved: [u32; 8],
    name: [c_char; 64],
}

const _: () = {
    assert!(size_of::<Module>() == 2616);
    assert!(size_of::<VmInfo>() == 372);
    assert!(size_of::<Region>() == 84);
    assert!(size_of::<ThreadInfo>() == 112);
};

fn totals() -> VmInfo {
    let mut info = VmInfo::default();
    let mut count = (size_of::<VmInfo>() / 4) as u32;
    if unsafe { task_info(mach_task_self_, 22, &mut info, &mut count) } != 0 {
        return VmInfo::default();
    }
    if count < 42 {
        // TASK_VM_INFO_REV2_COUNT
        info.min = 0;
        info.max = 0;
    }
    info
}

fn regions(descend: bool, mut visit: impl FnMut(u64, u64, &Region)) {
    let (mut addr, mut depth) = (0, 0);
    loop {
        let mut info = Region::default();
        let mut count = (size_of::<Region>() / 4) as u32;
        let mut size = 0;
        // Reset on each top-level lookup. Carrying a nested depth over to a
        // neighboring dyld shared-cache submap would turn it into file pages.
        if !descend {
            depth = 0;
        }
        if unsafe {
            vm_region_recurse_64(
                mach_task_self_,
                &mut addr,
                &mut size,
                &mut depth,
                &mut info,
                &mut count,
            )
        } != 0
            || size == 0
        {
            break;
        }
        if descend && info.submap != 0 {
            if depth >= 256 {
                break;
            }
            depth += 1;
            continue;
        }
        visit(addr, size, &info);
        let Some(next) = addr.checked_add(size) else {
            break;
        };
        addr = next;
    }
}

fn threads(mut visit: impl FnMut(Port)) -> i32 {
    let mut ports = ptr::null_mut();
    let mut n = 0;
    unsafe {
        let task = mach_task_self_;
        if task_threads(task, &mut ports, &mut n) != 0 {
            return -1;
        }
        for i in 0..n {
            let port = *ports.add(i as usize);
            visit(port);
            mach_port_deallocate(task, port);
        }
        vm_deallocate(task, ports as usize, n as usize * size_of::<Port>());
    }
    n as i32
}

const NAMES: [&CStr; 8] = [
    c"guest", c"code", c"malloc", c"gpu", c"stack", c"file", c"other", c"system",
];
const GUEST: usize = 0;
const CODE: usize = 1;
const MALLOC: usize = 2;
const GPU: usize = 3;
const STACK: usize = 4;
const FILE: usize = 5;
const OTHER: usize = 6;
const SYSTEM: usize = 7;

fn classify(addr: u64, region: &Region) -> usize {
    let mut guest = ptr::null_mut();
    let mut size = 0;
    unsafe {
        svc_guest_range(&mut guest, &mut size);
        if !guest.is_null() && addr.wrapping_sub(guest as u64) < size as u64 {
            return GUEST;
        }
        // Loader storage is allocated once and spans are stable for the
        // process lifetime. Do not borrow the rest of a live host module.
        let modules = g_mod;
        if !modules.is_null() {
            for i in 0..g_nmod {
                let m = modules.add(i as usize);
                if addr.wrapping_sub((*m).base) < (*m).size {
                    return CODE;
                }
            }
        }
    }
    match region.tag {
        // VM_MEMORY_* from mach/vm_statistics.h
        1..=4 | 7..=9 | 11 | 12 => MALLOC,
        21 | 88 | 100 => GPU,
        30 => STACK,
        _ if region.external != 0 => FILE,
        _ => OTHER,
    }
}

fn top_regions(mut visit: impl FnMut(u64, u64, &Region, usize)) {
    let (mut low, mut high) = (u64::MAX, 0);
    regions(false, |addr, size, r| {
        if r.submap != 0 && matches!(r.tag, 32 | 35) {
            low = low.min(addr);
            high = high.max(addr.saturating_add(size));
        }
    });
    regions(false, |addr, size, r| {
        let mut class = classify(addr, r);
        if class > CODE && (r.submap != 0 || (addr >= low && addr.saturating_add(size) <= high)) {
            class = SYSTEM;
        }
        visit(addr, size, r, class);
    });
}

/// # Safety
/// A non-null path must point to a NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dm_memstat_dump_regions(path: Text) -> i32 {
    if path.is_null() {
        return 0;
    }
    unsafe {
        let f = fopen(path, c"w".as_ptr());
        if f.is_null() {
            return 0;
        }
        fprintf(f, c"start\tsize MiB\tclass\tuser_tag\tshare_mode\tobj_id\tref_count\tresident MiB\tdirty MiB\tswapped MiB\tfile\n".as_ptr());
        let mib = |pages: u32| (pages as u64 * vm_page_size) >> 20;
        top_regions(|addr, size, r, class| {
            if size >= 1 << 20 || mib(r.resident) != 0 {
                fprintf(
                    f,
                    c"%#lx\t%lu\t%s\t%u\t%u\t%#x\t%u\t%llu\t%llu\t%llu\t%d\n".as_ptr(),
                    addr,
                    size >> 20,
                    NAMES[class].as_ptr(),
                    r.tag,
                    r.share_mode as u32,
                    r.object,
                    r.refs,
                    mib(r.resident),
                    mib(r.dirty),
                    mib(r.swapped),
                    r.external as i32,
                );
            }
        });
        (fclose(f) == 0) as i32
    }
}

const GB: f64 = 1073741824.0;
fn display_size(value: u64) -> [c_char; 32] {
    let mut out = [0; 32];
    unsafe {
        if value >= 1 << 30 {
            snprintf(
                out.as_mut_ptr(),
                out.len(),
                c"%.2f GB".as_ptr(),
                value as f64 / GB,
            );
        } else if value >= 1 << 20 {
            snprintf(
                out.as_mut_ptr(),
                out.len(),
                c"%.2f MB".as_ptr(),
                value as f64 / 1048576.,
            );
        } else if value >= 1 << 10 {
            snprintf(
                out.as_mut_ptr(),
                out.len(),
                c"%.1f KB".as_ptr(),
                value as f64 / 1024.,
            );
        } else {
            snprintf(out.as_mut_ptr(), out.len(), c"%llu B".as_ptr(), value);
        }
    }
    out
}

#[derive(Clone, Copy, Default)]
struct Span {
    addr: u64,
    size: u64,
    tag: u32,
    prot: u32,
}

fn rank(top: &mut [Span], item: Span) {
    if let Some(start) = top.iter().position(|span| item.size > span.size) {
        top[start..].rotate_right(1);
        top[start] = item;
    }
}

// Called by the host's crash handler. Do not allocate, lock sampler state,
// use the Objective-C runtime, or depend on any worker being scheduled.
/// # Safety
/// The host must keep its writable FILE stream valid for the entire census.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dm_vm_census(f: Ptr) {
    if f.is_null() {
        return;
    }
    let vi = totals();
    let (lo, hi) = (vi.min, vi.max);
    let mut prev = lo;
    let mut gaps = [Span::default(); 3];
    let mut top = [[Span::default(); 4]; 2];
    let mut sizes = [0u64; 8];
    let mut counts = [0u64; 8];
    let mut tags = [0u64; 256];
    top_regions(|addr, size, r, class| {
        if addr > prev {
            rank(
                &mut gaps,
                Span {
                    addr: prev,
                    size: addr - prev,
                    ..Span::default()
                },
            );
        }
        prev = prev.max(addr.saturating_add(size));
        sizes[class] = sizes[class].saturating_add(size);
        counts[class] += 1;
        if class == OTHER {
            let entry = &mut tags[(r.tag & 255) as usize];
            *entry = entry.saturating_add(size);
        }
        if class == FILE || (class == OTHER && r.tag != 31) {
            rank(
                &mut top[class - FILE],
                Span {
                    addr,
                    size,
                    tag: r.tag,
                    prot: r.protection,
                },
            );
        }
    });
    if hi > prev {
        rank(
            &mut gaps,
            Span {
                addr: prev,
                size: hi - prev,
                ..Span::default()
            },
        );
    }
    let used = sizes.iter().copied().fold(0u64, u64::saturating_add);
    let n = counts.iter().sum::<u64>();
    let threads = threads(|_| {});
    let [g0, g1, g2] = gaps.map(|g| display_size(g.size));
    unsafe {
        fprintf(f, c"[dm] address space: %.2f GB in %llu regions between %#llx and %#llx (%.2f GB); largest free %s at %#llx, then %s and %s; threads %d\n".as_ptr(),
            used as f64 / GB, n, lo, hi, hi.saturating_sub(lo) as f64 / GB, g0.as_ptr(), gaps[0].addr, g1.as_ptr(), g2.as_ptr(), threads);
        fprintf(f, c"[dm] address space by class (GB):".as_ptr());
        for (name, size) in NAMES.iter().zip(sizes) {
            fprintf(f, c" %s %.2f".as_ptr(), name.as_ptr(), size as f64 / GB);
        }
        fprintf(
            f,
            c"; footprint %.2f GB; other by VM tag:".as_ptr(),
            vi.footprint as f64 / GB,
        );
        for _ in 0..3 {
            let mut best = 0;
            for (i, &bytes) in tags.iter().enumerate() {
                if bytes > tags[best] {
                    best = i;
                }
            }
            if tags[best] == 0 {
                break;
            }
            fprintf(f, c" %d %.2f".as_ptr(), best as i32, tags[best] as f64 / GB);
            tags[best] = 0;
        }
        fprintf(f, c"\n[dm] address space regions: malloc %llu, gpu %llu, file %llu, other %llu; top file:".as_ptr(),
            counts[MALLOC], counts[GPU], counts[FILE], counts[OTHER]);
        for (i, entries) in top.iter().enumerate() {
            if i == 1 {
                fprintf(f, c"; top other(!31):".as_ptr());
            }
            for span in entries {
                if span.size == 0 {
                    break;
                }
                let size = display_size(span.size);
                fprintf(f, c" %#llx+%s(".as_ptr(), span.addr, size.as_ptr());
                if i == 1 {
                    fprintf(f, c"tag=%u,".as_ptr(), span.tag);
                }
                let flag = |mask, letter| if span.prot & mask != 0 { letter } else { b'-' } as i32;
                fprintf(
                    f,
                    c"%c%c%c)".as_ptr(),
                    flag(1, b'r'),
                    flag(2, b'w'),
                    flag(4, b'x'),
                );
            }
        }
        fprintf(f, c"\n".as_ptr());
    }
}

fn number(bytes: &[u8]) -> Option<i32> {
    if bytes.is_empty() {
        return None;
    }
    bytes.iter().try_fold(0i32, |n, &c| {
        if !c.is_ascii_digit() {
            return None;
        }
        n.checked_mul(10)?.checked_add((c - b'0') as i32)
    })
}

/// # Safety
/// Non-null text must point to a NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dm_memstat_dump_at(text: Text) -> i32 {
    if text.is_null() {
        return -1;
    }
    number(unsafe { CStr::from_ptr(text) }.to_bytes()).unwrap_or(-1)
}

/// # Safety
/// Non-null text must point to a NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dm_memstat_walk_interval(text: Text) -> i32 {
    unsafe { dm_memstat_dump_at(text) }.max(1)
}

#[unsafe(no_mangle)]
pub extern "C" fn dm_memstat_should_dump(second: i32, elapsed: f64) -> i32 {
    i32::from(second >= 0 && elapsed + 0.5 >= second as f64)
}

#[derive(Default, Clone, Copy)]
struct Class {
    size: u64,
    resident: u64,
    charged: u64,
}

struct Samples {
    rows: [Class; SYSTEM],
    seen: HashSet<(u32, u64)>,
}

fn classes(walk: bool) -> [Class; SYSTEM] {
    static CACHE: std::sync::LazyLock<Mutex<Samples>> = std::sync::LazyLock::new(|| {
        Mutex::new(Samples {
            rows: [Class::default(); SYSTEM],
            seen: HashSet::with_capacity(16384),
        })
    });
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let Samples { rows, seen } = &mut *cache;
    if walk {
        let page = unsafe { vm_page_size };
        // No-copy GPU mappings can alias the same VM object. Keep only one
        // charge per object and offset, without a fixed hash table that can
        // stop making progress when all 65,536 slots have been used.
        seen.clear();
        rows.fill(Class::default());
        regions(true, |addr, size, r| {
            let class = &mut rows[classify(addr, r)];
            class.size = class.size.saturating_add(size);
            class.resident += r.resident as u64 * page;
            if r.external == 0 && seen.insert((r.object, r.offset >> 14)) {
                class.charged += (r.dirty as u64 + r.swapped as u64) * page;
            }
        });
    }
    *rows
}

unsafe fn metal_allocated(dev: Ptr) -> u64 {
    if dev.is_null() {
        return 0;
    }
    unsafe {
        let send: unsafe extern "C" fn(Ptr, Ptr) -> u64 =
            core::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        send(dev, sel_registerName(c"currentAllocatedSize".as_ptr()))
    }
}

/// # Safety
/// Pass a writable FILE stream and either nil or a valid MTLDevice.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dm_memstat_sample(f: Ptr, t: f64, dev: Ptr, walk: i32) {
    if f.is_null() {
        return;
    }
    let vi = totals();
    let rows = classes(walk != 0);
    let mut sum = 0;
    unsafe {
        fprintf(
            f,
            c"%.0f\t%llu\t0\t%llu\t%llu\t%llu\t%lld\t%lld".as_ptr(),
            t,
            vi.footprint >> 20,
            metal_allocated(dev) >> 20,
            vi.internal >> 20,
            vi.compressed >> 20,
            vi.graphics.wrapping_add(vi.graphics_compressed) >> 20,
            (vi.remaining >> 20) as i64,
        );
        for class in rows {
            sum += class.charged;
            fprintf(
                f,
                c"\t%llu/%llu/%llu".as_ptr(),
                class.size >> 20,
                class.resident >> 20,
                class.charged >> 20,
            );
        }
        fprintf(
            f,
            c"\t%llu\t%lld\n".as_ptr(),
            sum >> 20,
            (vi.footprint.wrapping_sub(sum) as i64) >> 20,
        );
        fflush(f);
    }
}

fn memory_worker(path: CString, every: i32, dump: i32) {
    unsafe {
        let f = fopen(path.as_ptr(), c"w".as_ptr());
        if f.is_null() {
            dm_log(c"[dm] memstat: cannot open %s".as_ptr(), path.as_ptr());
            return;
        }
        dm_log(c"[dm] memstat: regions every %d s".as_ptr(), every);
        fprintf(f,c"# unit MiB; kernel accounting internal / compressed / graphics ledger / headroom to the limit; class columns = virtual/resident/charged (deduplicated per object); charged total = Σ private charged; unattributed = phys_footprint − charged total\nseconds\tphys_footprint\tavailable\tmetal_alloc\tinternal\tcompressed\tgraphics\theadroom".as_ptr());
        for name in &NAMES[..SYSTEM] {
            fprintf(f, c"\t%s".as_ptr(), name.as_ptr());
        }
        fprintf(f, c"\tcharged total\tunattributed\n".as_ptr());
        let pool = objc_autoreleasePoolPush();
        // MTLCreateSystemDefaultDevice returns a retained reference. It is
        // held until process exit, just like this sampler's output stream.
        let dev = MTLCreateSystemDefaultDevice();
        objc_autoreleasePoolPop(pool);
        let start = now_ns();
        let mut remaining = 0;
        let mut target = dump;
        loop {
            let elapsed = now_ns().saturating_sub(start) as f64 / 1e9;
            dm_memstat_sample(f, elapsed, dev, i32::from(remaining == 0));
            if dm_memstat_should_dump(target, elapsed) != 0 {
                target = -1;
                let mut name = path.as_bytes().to_owned();
                name.extend_from_slice(b".regions");
                if let Ok(name) = CString::new(name) {
                    if dm_memstat_dump_regions(name.as_ptr()) != 0 {
                        dm_log(
                            c"[dm] memstat: wrote regions to %s at %.1f s".as_ptr(),
                            name.as_ptr(),
                            elapsed,
                        );
                    } else {
                        dm_log(
                            c"[dm] memstat: cannot write regions to %s".as_ptr(),
                            name.as_ptr(),
                        );
                    }
                }
            }
            remaining = if remaining == 0 {
                every - 1
            } else {
                remaining - 1
            };
            thread::sleep(Duration::from_secs(1));
        }
    }
}

fn thread_stats(port: Port) -> Option<(u64, ThreadInfo)> {
    let mut info: ThreadInfo = unsafe { core::mem::zeroed() };
    let mut id = [0u64; 3];
    let (mut extended, mut identifier) = (28, 6);
    unsafe {
        if thread_info(port, 5, (&raw mut info).cast(), &mut extended) != 0
            || thread_info(port, 4, id.as_mut_ptr().cast(), &mut identifier) != 0
        {
            return None;
        }
    }
    info.name[63] = 0;
    Some((id[0], info))
}

pub(crate) unsafe fn cpu_sample(f: Ptr, last: &mut HashMap<u64, u64>, elapsed: f64, dt: f64) {
    let mut total = 0.;
    let count = threads(|port| {
        let Some((id, info)) = thread_stats(port) else {
            return;
        };
        let cpu = info.user.saturating_add(info.system);
        let Some(prev) = last.get_mut(&id) else {
            if last.len() < 512 {
                last.insert(id, cpu);
            }
            return;
        };
        let pct = cpu.saturating_sub(*prev) as f64 / 1e9 / dt * 100.;
        *prev = cpu;
        total += pct;
        if pct >= 0.5 {
            let mut guest = [0; 96];
            unsafe {
                let pt = pthread_from_mach_thread_np(port);
                let name = if !pt.is_null() && thr_name_of(pt, guest.as_mut_ptr(), guest.len()) != 0
                {
                    guest[95] = 0;
                    guest.as_ptr()
                } else if info.name[0] != 0 {
                    info.name.as_ptr()
                } else {
                    c"-".as_ptr()
                };
                fprintf(
                    f,
                    c"%.0f\t%llu\t%s\t%.1f\n".as_ptr(),
                    elapsed,
                    id,
                    name,
                    pct,
                );
            }
        }
    });
    if count >= 0 {
        unsafe {
            fprintf(f, c"%.0f\t-\ttotal\t%.1f\n".as_ptr(), elapsed, total);
            fflush(f);
        }
    }
}

fn cpu_worker(spec: Vec<u8>) {
    let mut parts = spec.splitn(2, |&b| b == b',');
    let Ok(path) = CString::new(parts.next().unwrap_or_default()) else {
        return;
    };
    // An invalid interval must never start a sleep(0) busy loop.
    let interval = parts
        .next()
        .and_then(number)
        .filter(|v| *v > 0)
        .unwrap_or(10);
    unsafe {
        let f = fopen(path.as_ptr(), c"w".as_ptr());
        if f.is_null() {
            return;
        }
        fprintf(f, c"seconds\tthread ID\tthread name\tCPU%%\n".as_ptr());
        fflush(f);
        let mut last = HashMap::with_capacity(512);
        let start = now_ns();
        let mut prev = start;
        loop {
            thread::sleep(Duration::from_secs(interval as u64));
            let now = now_ns();
            if now > prev {
                cpu_sample(
                    f,
                    &mut last,
                    (now - start) as f64 / 1e9,
                    (now - prev) as f64 / 1e9,
                );
                prev = now;
            }
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn dm_diag_samplers_start() {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    let env = |key| {
        std::env::var_os(key)
            .filter(|v| !v.is_empty())
            .map(|v| v.into_encoded_bytes())
    };
    if let Some(bytes) = env("DM_MEMSTAT")
        && let Ok(path) = CString::new(bytes)
    {
        let value = |key| env(key).and_then(|v| number(&v)).unwrap_or(-1);
        let interval = value("DM_MEMSTAT_WALK").max(1);
        let dump = value("DM_MEMSTAT_DUMP");
        let _ = thread::Builder::new()
            .name("memstat".into())
            .spawn(move || memory_worker(path, interval, dump));
    }
    if let Some(spec) = env("DM_THRCPU") {
        let _ = thread::Builder::new()
            .name("thrcpu".into())
            .spawn(move || cpu_worker(spec));
    }
}

#[cfg(feo_host_msl)]
pub(crate) fn guest_file_vm() -> [u64; 4] {
    let info = totals();
    let other = info.other;
    [info.footprint, info.internal, info.compressed, other[1]]
}
