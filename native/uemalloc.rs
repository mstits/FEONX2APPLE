// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Unreal's guest allocator backed by a dedicated Darwin malloc zone.
//! The loader installs the vtable before the first guest thread starts.
//! Its callers are quiescent during teardown, except for TLS destructors.
use std::{
    cell::Cell,
    ffi::{c_char, c_void},
    mem::{MaybeUninit, offset_of},
    ptr::{self, null_mut},
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, AtomicI64, AtomicPtr, AtomicU64, Ordering::Relaxed},
    },
};

type Ptr = *mut c_void;
type Observer = unsafe extern "C" fn(*mut u64, i32);
const OBS_UE_MALLOC: i32 = 21;

// Immutable loader fields from dm.h. Keep the unrelated runtime state opaque.
#[repr(C)]
struct Module {
    name: [u8; 16],
    _dir: MaybeUninit<usize>,
    base: *mut u8,
    size: usize,
    guest_size: usize,
    _span: MaybeUninit<[u8; 16]>,
    text_end: usize,
    ro_off: usize,
    data_off: usize,
    _key: MaybeUninit<[u8; 16]>,
    vt: usize,
    slot: u32,
    obj: usize,
    cut: usize,
    insn: u32,
    _other: MaybeUninit<[u8; 2180]>,
    build_id: [u8; 33],
    _tail: MaybeUninit<[u8; 263]>,
}

// Only the first callback of malloc_zone_t is needed for usable sizes.
#[repr(C)]
struct Zone {
    _reserved: [Ptr; 2],
    size: unsafe extern "C" fn(*mut Zone, *const c_void) -> usize,
}

const _: () = {
    assert!(size_of::<Module>() == 2616 && align_of::<Module>() == 8);
    assert!(offset_of!(Module, base) == 24 && offset_of!(Module, guest_size) == 40);
    assert!(offset_of!(Module, text_end) == 64 && offset_of!(Module, vt) == 104);
    assert!(offset_of!(Module, slot) == 112 && offset_of!(Module, obj) == 120);
    assert!(offset_of!(Module, cut) == 128 && offset_of!(Module, insn) == 136);
    assert!(offset_of!(Module, build_id) == 2320 && offset_of!(Zone, size) == 16);
};

unsafe extern "C" {
    static mut g_mod: *const Module;
    static mut g_nmod: i32;
    fn dm_log(format: *const c_char, ...);
    fn gate_obs_present(id: i32) -> i32;
    fn gate_obs_set(id: i32, observer: Option<Observer>);
    fn dm_guest_as_contains(address: usize) -> i32;

    fn malloc_create_zone(start: usize, flags: u32) -> *mut Zone;
    fn malloc_set_zone_name(zone: *mut Zone, name: *const c_char);
    fn malloc_destroy_zone(zone: *mut Zone);
    fn malloc_zone_malloc(zone: *mut Zone, size: usize) -> Ptr;
    fn malloc_zone_memalign(zone: *mut Zone, alignment: usize, size: usize) -> Ptr;
    fn malloc_zone_realloc(zone: *mut Zone, p: Ptr, size: usize) -> Ptr;
    fn malloc_zone_free(zone: *mut Zone, p: Ptr);
    fn malloc_good_size(size: usize) -> usize;
    fn calloc(count: usize, size: usize) -> *mut u8;
    fn free(p: Ptr);
    fn pthread_key_create(key: *mut usize, destructor: Option<unsafe extern "C" fn(Ptr)>) -> i32;
    fn pthread_setspecific(key: usize, value: *const c_void) -> i32;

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

static ZONE: AtomicPtr<Zone> = AtomicPtr::new(null_mut());
static USED: AtomicI64 = AtomicI64::new(0);
static PEAK: AtomicI64 = AtomicI64::new(0);
const GIB: f64 = 1073741824.0;

fn account(delta: i64) {
    let after = USED.fetch_add(delta, Relaxed).wrapping_add(delta);
    if delta > 0 && after > PEAK.load(Relaxed) {
        let previous = PEAK.fetch_max(after, Relaxed);
        if after >> 28 > previous >> 28 {
            unsafe {
                dm_log(
                    c"[dm] [mem] Unreal heap (host malloc zone) up to %.2f GB in use".as_ptr(),
                    after as f64 / GIB,
                );
            }
        }
    }
}

const MAX_CACHED: usize = 32 << 10;
const SLOTS: usize = 1080;
// (first slot, capacity) for power-of-two size classes from 16 B to 32 KiB.
const CLASSES: [(usize, usize); 12] = [
    (0, 512),
    (512, 256),
    (768, 128),
    (896, 64),
    (960, 32),
    (992, 16),
    (1008, 16),
    (1024, 16),
    (1040, 16),
    (1056, 8),
    (1064, 8),
    (1072, 8),
];

struct Ring {
    blocks: [Ptr; SLOTS],
    sizes: [u16; SLOTS],
    head: [u16; CLASSES.len()],
    count: [u16; CLASSES.len()],
    delta: i64,
    epoch: u64,
}

fn class(n: usize) -> usize {
    (28 - (n.max(16) as u32 - 1).leading_zeros()) as usize
}

impl Ring {
    // Some callers still read a freed block after intervening allocations.
    // Keep the newest half of each thread's FIFO completely untouched.
    fn take(&mut self, need: usize, alignment: usize) -> Ptr {
        let c = class(need);
        let (off, cap) = CLASSES[c];
        let head = self.head[c] as usize;
        let available = (self.count[c] as usize).saturating_sub(cap / 2);
        for k in 0..available.min(4) {
            let idx = off + ((head + k) & (cap - 1));
            let size = self.sizes[idx] as usize;
            let p = self.blocks[idx];
            if size < need || p.addr() & (alignment - 1) != 0 {
                continue;
            }
            let first = off + head;
            self.blocks[idx] = self.blocks[first];
            self.sizes[idx] = self.sizes[first];
            self.blocks[first] = null_mut();
            self.sizes[first] = 0;
            self.head[c] = ((head + 1) & (cap - 1)) as u16;
            self.count[c] -= 1;
            self.add(size as i64);
            return p;
        }
        null_mut()
    }

    fn put(&mut self, p: Ptr, size: usize) -> Ptr {
        let c = class(size);
        let (off, cap) = CLASSES[c];
        let head = self.head[c] as usize;
        let count = self.count[c] as usize;
        let idx = off + ((head + count) & (cap - 1));
        if count == cap {
            self.head[c] = ((head + 1) & (cap - 1)) as u16;
        } else {
            self.count[c] += 1;
        }
        self.sizes[idx] = size as u16;
        std::mem::replace(&mut self.blocks[idx], p)
    }

    fn add(&mut self, delta: i64) {
        self.delta += delta;
        if self.delta.unsigned_abs() >= 1 << 20 {
            account(std::mem::take(&mut self.delta));
        }
    }
}

// A worker may exit after its zone was destroyed. Keep the key and lifetime
// fence outside the guest reset and never free old pointers into a new zone.
#[unsafe(link_section = "__DATA,__dm_keep")]
static KEY: OnceLock<Option<usize>> = OnceLock::new();
// The pthread key owns destruction. This trivial TLS mirror avoids a key
// lookup and OnceLock check on every vtable allocation and free.
thread_local! {
    static LOCAL: Cell<*mut Ring> = const { Cell::new(null_mut()) };
}
#[unsafe(link_section = "__DATA,__dm_keep")]
static EPOCH: AtomicU64 = AtomicU64::new(0);
#[unsafe(link_section = "__DATA,__dm_keep")]
static DRAIN: Mutex<()> = Mutex::new(());

unsafe extern "C" fn destroy(raw: Ptr) {
    LOCAL.set(null_mut());
    // SAFETY: pthread clears its key before this destructor, or trim has
    // detached it explicitly. This thread has exclusive ownership.
    unsafe {
        let r = &*raw.cast::<Ring>();
        {
            let _guard = DRAIN.lock().unwrap_or_else(|e| e.into_inner());
            let zone = ZONE.load(Relaxed);
            if !zone.is_null() && r.epoch == EPOCH.load(Relaxed) {
                if r.delta != 0 {
                    account(r.delta);
                }
                for &p in &r.blocks {
                    if !p.is_null() {
                        malloc_zone_free(zone, p);
                    }
                }
            }
        }
        free(raw);
    }
}

fn drain() {
    if let Some(&Some(key)) = KEY.get() {
        unsafe {
            let p: Ptr = LOCAL.get().cast();
            if !p.is_null() && pthread_setspecific(key, ptr::null()) == 0 {
                destroy(p);
            }
        }
    }
}

#[cold]
fn make_ring() -> *mut Ring {
    let Some(key) = *KEY.get_or_init(|| {
        let mut key = 0;
        (unsafe { pthread_key_create(&mut key, Some(destroy)) } == 0).then_some(key)
    }) else {
        return null_mut();
    };
    // Zero is an empty ring. Keep this allocation off the small guest stack
    // and outside the zone. A failed cache allocation falls back to free.
    unsafe {
        let r = calloc(1, size_of::<Ring>()).cast::<Ring>();
        if !r.is_null() {
            (*r).epoch = EPOCH.load(Relaxed);
            if pthread_setspecific(key, r.cast()) != 0 {
                free(r.cast());
                return null_mut();
            }
            LOCAL.set(r);
        }
        r
    }
}

#[inline]
fn ring() -> *mut Ring {
    let r = LOCAL.get();
    if r.is_null() || unsafe { (*r).epoch } == EPOCH.load(Relaxed) {
        return r;
    }
    drain();
    null_mut()
}

#[inline]
fn add(r: *mut Ring, delta: i64) {
    // SAFETY: a live ring belongs only to the current pthread.
    if let Some(cache) = unsafe { r.as_mut() } {
        cache.add(delta);
    } else {
        account(delta);
    }
}

fn alignment(n: usize, a: u32) -> usize {
    // Span headers are recovered by rounding interior pointers down to 64 KiB.
    (a as usize).max(if n >= 65536 { 65536 } else { 16 })
}

unsafe fn usable(p: Ptr) -> usize {
    let z = ZONE.load(Relaxed);
    unsafe { ((*z).size)(z, p) }
}

fn allocate(n: usize, a: u32) -> Ptr {
    let align = alignment(n, a);
    let need = n.max(1);
    let r = ring();
    if need <= MAX_CACHED && !r.is_null() {
        let p = unsafe { (*r).take(need, align) };
        if !p.is_null() {
            return p;
        }
    }
    let zone = ZONE.load(Relaxed);
    unsafe {
        let p = if align == 16 {
            malloc_zone_malloc(zone, need)
        } else {
            malloc_zone_memalign(zone, align, need)
        };
        if !p.is_null() {
            add(r, usable(p) as i64);
        }
        p
    }
}

unsafe fn release(p: Ptr, size: usize) {
    let mut r = ring();
    if size <= MAX_CACHED && r.is_null() {
        r = make_ring();
    }
    add(r, -(size as i64));
    let evicted = if size <= MAX_CACHED && !r.is_null() {
        unsafe { (*r).put(p, size) }
    } else {
        p
    };
    if !evicted.is_null() {
        unsafe { malloc_zone_free(ZONE.load(Relaxed), evicted) };
    }
}

unsafe fn resize(p: Ptr, n: usize, a: u32) -> Ptr {
    if p.is_null() {
        return allocate(n, a);
    }
    let old = unsafe { usable(p) };
    if n == 0 {
        unsafe { release(p, old) };
        return null_mut();
    }
    let align = alignment(n, a);
    // Small blocks must go through quarantine. For large blocks first let
    // Darwin attempt an in-place resize, then repair any lost alignment.
    let (src, size) = if old <= MAX_CACHED {
        if n <= old
            && (n > old / 2 || unsafe { malloc_good_size(n) } >= old)
            && p.addr() & (align - 1) == 0
        {
            return p;
        }
        (p, old)
    } else {
        let q = unsafe { malloc_zone_realloc(ZONE.load(Relaxed), p, n) };
        if q.is_null() {
            return null_mut();
        }
        let size = unsafe { usable(q) };
        add(ring(), size as i64 - old as i64);
        if q.addr() & (align - 1) == 0 {
            return q;
        }
        (q, size)
    };
    let moved = allocate(n, a);
    if moved.is_null() {
        if src == p {
            return null_mut();
        }
        // The original pointer is gone. Returning null would leave it dangling.
        unsafe {
            dm_log(c"[dm] FATAL Unreal heap: out of memory aligning a moved block (%zu bytes, alignment %zu, %.2f GB in use)".as_ptr(), n, align, USED.load(Relaxed) as f64 / GIB);
        }
        std::process::abort();
    }
    unsafe {
        ptr::copy_nonoverlapping(src.cast::<u8>(), moved.cast(), old.min(n));
        release(src, size);
    }
    moved
}

// These callbacks are reached via the guest's FMalloc interface. Only UE3
// uses 32-bit counts and writes a four-byte size result.
extern "C" fn alloc(_: Ptr, n: usize, a: u32) -> Ptr {
    let p = allocate(n, a);
    if p.is_null() {
        unsafe {
            dm_log(
                c"[dm] FATAL Unreal heap: out of memory (%zu bytes, alignment %u, %.2f GB in use)"
                    .as_ptr(),
                n,
                a,
                USED.load(Relaxed) as f64 / GIB,
            );
        }
        std::process::abort();
    }
    p
}
extern "C" fn try_alloc(_: Ptr, n: usize, a: u32) -> Ptr {
    allocate(n, a)
}
unsafe extern "C" fn realloc(_: Ptr, p: Ptr, n: usize, a: u32) -> Ptr {
    let q = unsafe { resize(p, n, a) };
    if q.is_null() && n != 0 {
        unsafe {
            dm_log(c"[dm] FATAL Unreal heap: out of memory in Realloc (%zu bytes, alignment %u, %.2f GB in use)".as_ptr(), n, a, USED.load(Relaxed) as f64 / GIB);
        }
        std::process::abort();
    }
    q
}
unsafe extern "C" fn try_realloc(_: Ptr, p: Ptr, n: usize, a: u32) -> Ptr {
    unsafe { resize(p, n, a) }
}
unsafe extern "C" fn dealloc(_: Ptr, p: Ptr) {
    if !p.is_null() {
        unsafe { release(p, usable(p)) };
    }
}
extern "C" fn quantize(_: Ptr, n: usize, _: u32) -> usize {
    unsafe { malloc_good_size(n) }
}
unsafe extern "C" fn get_size(_: Ptr, p: Ptr, out: *mut usize) -> bool {
    if p.is_null() {
        return false;
    }
    unsafe { out.write(usable(p)) };
    true
}
extern "C" fn alloc32(this: Ptr, n: u32, a: u32) -> Ptr {
    alloc(this, n as usize, a)
}
unsafe extern "C" fn realloc32(this: Ptr, p: Ptr, n: u32, a: u32) -> Ptr {
    unsafe { realloc(this, p, n as usize, a) }
}
extern "C" fn quantize32(_: Ptr, n: u32, _: u32) -> u32 {
    u32::try_from(unsafe { malloc_good_size(n as usize) }).unwrap_or(n)
}
unsafe extern "C" fn get_size32(_: Ptr, p: Ptr, out: *mut u32) -> bool {
    if p.is_null() {
        return false;
    }
    unsafe { out.write(usable(p) as u32) };
    true
}
extern "C" fn trim(_: Ptr) {
    drain();
}
extern "C" fn noop(_: Ptr) {}

// All unspecified slots remain guest functions, including UE5.6's zeroed
// allocation callbacks which dispatch via the replaced Malloc slot.
struct Layout {
    name: u32,
    count: usize,
    // Malloc, TryMalloc, Realloc, TryRealloc, Free, QuantizeSize, GetAllocationSize
    ops: [usize; 7],
    trim: &'static [usize],
    noop: &'static [usize],
}
const UE3: Layout = Layout {
    name: u32::MAX,
    count: 25,
    ops: [4, 0, 5, 0, 6, 3, 20],
    trim: &[13, 22],
    noop: &[21],
};
const LAYOUTS: &[Layout] = &[
    UE3,
    Layout {
        name: 17,
        count: 19,
        ops: [3, 0, 4, 0, 5, 6, 7],
        trim: &[8, 10],
        noop: &[9, 14],
    },
    Layout {
        name: 19,
        count: 21,
        ops: [3, 4, 5, 6, 7, 8, 9],
        trim: &[10, 12],
        noop: &[11, 16],
    },
    Layout {
        name: 22,
        count: 26,
        ops: [6, 7, 8, 9, 10, 11, 12],
        trim: &[13, 15],
        noop: &[14, 19],
    },
    Layout {
        name: 23,
        count: 25,
        ops: [3, 4, 5, 6, 7, 8, 9],
        trim: &[12, 13, 16],
        noop: &[14, 15],
    },
    Layout {
        name: 26,
        count: 32,
        ops: [6, 7, 8, 9, 10, 13, 14],
        trim: &[15, 19],
        noop: &[16, 17, 18, 23],
    },
];

// Itanium ABI: two header words (offset to top and RTTI) before the address point.
static mut TABLE: [Ptr; 34] = [null_mut(); 34];
static mut BUILD: [u8; 8] = [0; 8];
static LOGGED: AtomicBool = AtomicBool::new(false);

fn slots() -> *mut Ptr {
    (&raw mut TABLE).cast::<Ptr>().wrapping_add(2)
}

unsafe fn fill(m: &Module, layout: &Layout) {
    let narrow = layout.name == UE3.name;
    let functions = [
        if narrow { alloc32 as Ptr } else { alloc as Ptr },
        try_alloc as Ptr,
        if narrow {
            realloc32 as Ptr
        } else {
            realloc as Ptr
        },
        try_realloc as Ptr,
        dealloc as Ptr,
        if narrow {
            quantize32 as Ptr
        } else {
            quantize as Ptr
        },
        if narrow {
            get_size32 as Ptr
        } else {
            get_size as Ptr
        },
    ];
    unsafe {
        let raw = &raw mut TABLE;
        let table = &mut *raw;
        ptr::copy_nonoverlapping(
            m.base.add(m.vt - 16),
            table.as_mut_ptr().cast(),
            (layout.count + 2) * 8,
        );
        let slots = &mut table[2..];
        for (idx, f) in layout.ops.into_iter().zip(functions) {
            if idx != 0 {
                slots[idx] = f;
            }
        }
        for &i in layout.trim {
            slots[i] = trim as Ptr;
        }
        for &i in layout.noop {
            slots[i] = noop as Ptr;
        }
        ptr::copy_nonoverlapping(m.build_id.as_ptr(), (&raw mut BUILD).cast(), 8);
        let zone = malloc_create_zone(0, 0);
        if zone.is_null() {
            dm_log(c"[dm] FATAL Unreal heap: cannot create malloc zone".as_ptr());
            std::process::abort();
        }
        malloc_set_zone_name(zone, c"guest Unreal heap".as_ptr());
        ZONE.store(zone, Relaxed);
    }
}

unsafe extern "C" fn object_made(regs: *mut u64, param: i32) {
    // OBS_UE_MALLOC identifies the just-created object by its register.
    unsafe {
        let obj = *regs.add(param as usize);
        (obj as *mut *mut Ptr).write_unaligned(slots());
        if !LOGGED.swap(true, Relaxed) {
            dm_log(c"[dm] main %.8s: Unreal's allocator (FMallocBinned3 at %#llx) runs on a host malloc zone".as_ptr(), (&raw const BUILD).cast::<c_char>(), obj);
        }
    }
}

fn fits(offset: usize, len: usize, limit: usize) -> bool {
    offset.checked_add(len).is_some_and(|end| end <= limit)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_ue_malloc_install() {
    // SAFETY: the module array and its relocated images are stable while
    // the loader owns the guest. Validate offsets before touching the image.
    unsafe {
        for i in 0..g_nmod {
            let m = &*g_mod.add(i as usize);
            if !m.name.starts_with(b"main\0") || m.vt == 0 {
                continue;
            }
            let build = m.build_id.as_ptr().cast::<c_char>();
            if m.obj != 0 {
                if m.cut == 0
                    || m.insn == 0
                    || m.base.is_null()
                    || !fits(m.cut, 4, m.text_end.min(m.size))
                    || m.base.add(m.cut).cast::<u32>().read_unaligned() != m.insn
                {
                    dm_log(c"[dm] [RED] main %.8s: main is rewritten without the allocator cut (its patches.py): Unreal's own allocator runs".as_ptr(), build);
                    return;
                }
                if m.obj < m.data_off
                    || !fits(m.obj, 8, m.guest_size.min(m.size))
                    || m.vt < m.ro_off.max(16)
                    || !fits(m.vt, UE3.count * 8, m.guest_size.min(m.size))
                {
                    dm_log(c"[dm] [RED] main %.8s: UE3 allocator fixups out of range: Unreal's own allocator runs".as_ptr(), build);
                    return;
                }
                fill(m, &UE3);
                m.base
                    .add(m.obj)
                    .cast::<*mut Ptr>()
                    .write_unaligned(slots());
                dm_log(
                    c"[dm] main %.8s: Unreal's allocator (main+%#llx) runs on a host malloc zone"
                        .as_ptr(),
                    build,
                    m.obj as u64,
                );
                return;
            }
            let Some(layout) = LAYOUTS.iter().find(|l| l.name == m.slot) else {
                dm_log(c"[dm] [RED] main: Unreal's FMallocBinned3 has its name getter at slot %u, a layout the host does not know: Unreal's own allocator runs on cut code".as_ptr(), m.slot);
                return;
            };
            if gate_obs_present(OBS_UE_MALLOC) == 0 {
                dm_log(c"[dm] [RED] main: the fixups name Unreal's FMallocBinned3 but main has no allocator gate: the allocator would have no vtable".as_ptr());
                return;
            }
            if m.base.is_null() || m.vt < 16 || !fits(m.vt, layout.count * 8, m.size) {
                dm_log(c"[dm] [RED] main: Unreal allocator vtable outside the module".as_ptr());
                return;
            }
            fill(m, layout);
            gate_obs_set(OBS_UE_MALLOC, Some(object_made));
            return;
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn dm_ue_malloc_teardown() {
    drain();
    let zone = {
        let _guard = DRAIN.lock().unwrap_or_else(|e| e.into_inner());
        EPOCH.fetch_add(1, Relaxed);
        ZONE.swap(null_mut(), Relaxed)
    };
    unsafe {
        if !zone.is_null() {
            malloc_destroy_zone(zone);
        }
        TABLE = [null_mut(); 34];
        BUILD = [0; 8];
    }
    USED.store(0, Relaxed);
    PEAK.store(0, Relaxed);
}

// Guest stacks can start inside a heap block, so a zone-size lookup is
// insufficient. The SVC caller already checked the guest's own mappings.
#[unsafe(no_mangle)]
extern "C" fn dm_ue_heap_owns(a: u64, n: u64) -> i32 {
    let Some(end) = a.checked_add(n) else {
        return 0;
    };
    if ZONE.load(Relaxed).is_null() || a == 0 || n == 0 {
        return 0;
    }
    let mut address = a as usize;
    let mut size = 0;
    const BASIC_INFO_64: i32 = 9;
    let mut info = [0i32; 9];
    let mut count = info.len() as u32;
    let mut object = 0;
    unsafe {
        if dm_guest_as_contains(address) != 0 || dm_guest_as_contains(end as usize - 1) != 0 {
            return 0;
        }
        let task = mach_task_self_;
        if vm_region_64(
            task,
            &mut address,
            &mut size,
            BASIC_INFO_64,
            info.as_mut_ptr(),
            &mut count,
            &mut object,
        ) != 0
        {
            return 0;
        }
        if object != 0 {
            mach_port_deallocate(task, object);
        }
    }
    i32::from(address <= a as usize && end as usize - address <= size && info[0] & 3 == 3)
}
