// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Intercept only allocators constructed for the guest stack range. Other
//! address spaces and forbidden-region policies remain under SDK control.
use crate::force::{Entry, service};
use core::ffi::{CStr, c_char, c_void};
use std::sync::{Mutex, MutexGuard};

type Ptr = *mut c_void;
type Constructor = unsafe extern "C" fn(Ptr, u64, u64, u64);
type BaseConstructor = unsafe extern "C" fn(Ptr, u64, u64, u64, *const c_void, usize);
type Random = Option<unsafe extern "C" fn(u64) -> u64>;
type Allocate1 = unsafe extern "C" fn(Ptr, usize, usize) -> u64;
type Allocate2 = unsafe extern "C" fn(Ptr, usize, usize, usize) -> u64;
type Allocate3 = unsafe extern "C" fn(Ptr, usize, usize, usize, Random) -> u64;

const C1: &CStr = c"_ZN2nn2os6detail21AddressSpaceAllocatorC1Emmm";
const C2: &CStr = c"_ZN2nn2os6detail21AddressSpaceAllocatorC2Emmm";
const BASE: &CStr = c"_ZN2nn2os6detail25AddressSpaceAllocatorBaseImmEC2EmmmPKNS1_36AddressSpaceAllocatorForbiddenRegionEm";
const V1: &CStr = c"_ZN2nn2os6detail21AddressSpaceAllocator13AllocateSpaceEmm";
const V2: &CStr = c"_ZN2nn2os6detail25AddressSpaceAllocatorBaseImmE13AllocateSpaceEmmm";
const V3: &CStr = c"_ZN2nn2os6detail25AddressSpaceAllocatorBaseImmE13AllocateSpaceEmmmPFmmE";
const TRACK: &CStr = c"record stack-region allocator instance and guard size for deterministic stack placement (hle_svc.c dm_stack_alloc)";
const ROUTE: &CStr = c"deterministic stack placement in the guest stack region; non-stack allocators pass through to the SDK";

#[unsafe(no_mangle)]
#[unsafe(link_section = "__DATA,swforce")]
static feo_stack_services: [Entry; 6] = [
    service!(C1, TRACK, ctor_c1(Ptr, u64, u64, u64)),
    service!(C2, TRACK, ctor_c2(Ptr, u64, u64, u64)),
    service!(
        BASE,
        TRACK,
        base_ctor(Ptr, u64, u64, u64, *const c_void, usize)
    ),
    service!(V1, ROUTE, alloc_v1(Ptr, usize, usize) -> u64),
    service!(V2, ROUTE, alloc_v2(Ptr, usize, usize, usize) -> u64),
    service!(V3, ROUTE, alloc_v3(Ptr, usize, usize, usize, Random) -> u64),
];

unsafe extern "C" {
    fn dm_sdk_modules(out: *mut Ptr, max: i32) -> i32;
    fn module_sym(module: Ptr, name: *const c_char) -> Ptr;
    fn dm_sdk_major() -> i32;
    fn dm_guest_regions(base: *mut u64, size: *mut u64, stack: *mut u64, capacity: *mut u64);
    fn dm_stack_region_matches(start: u64, end: u64) -> i32;
    fn dm_stack_alloc(size: usize, align: usize, offset: usize, guard: usize) -> u64;
    fn dm_log(format: *const c_char, ...);
}

fn symbol(name: &CStr) -> Ptr {
    let mut modules = [core::ptr::null_mut(); 16];
    // SAFETY: The loader fills at most 16 entries, SDK first. These opaque
    // module handles remain live until guest threads park for teardown.
    let count = unsafe { dm_sdk_modules(modules.as_mut_ptr(), modules.len() as i32) };
    for module in modules.into_iter().take(count.max(0) as usize) {
        let address = unsafe { module_sym(module, name.as_ptr()) };
        if !address.is_null() {
            return address;
        }
    }
    core::ptr::null_mut()
}

#[derive(Clone, Copy)]
struct Sdk {
    c1: Option<Constructor>,
    c2: Option<Constructor>,
    base: Option<BaseConstructor>,
    v1: Option<Allocate1>,
    v2: Option<Allocate2>,
    v3: Option<Allocate3>,
}

impl Sdk {
    fn load() -> Self {
        use core::mem::transmute;
        // SAFETY: Each mangled name above fixes its corresponding ABI.
        // On arm64 macOS a null symbol represents an absent function.
        unsafe {
            Self {
                c1: transmute::<Ptr, Option<Constructor>>(symbol(C1)),
                c2: transmute::<Ptr, Option<Constructor>>(symbol(C2)),
                base: transmute::<Ptr, Option<BaseConstructor>>(symbol(BASE)),
                v1: transmute::<Ptr, Option<Allocate1>>(symbol(V1)),
                v2: transmute::<Ptr, Option<Allocate2>>(symbol(V2)),
                v3: transmute::<Ptr, Option<Allocate3>>(symbol(V3)),
            }
        }
    }
}

fn required<T>(entry: Option<T>, name: &CStr) -> T {
    entry.unwrap_or_else(|| {
        unsafe { dm_log(c"[dm] FATAL %s not found in sdk".as_ptr(), name.as_ptr()) };
        std::process::abort()
    })
}

struct State {
    sdk: Option<Sdk>,
    // Application-owned C++ object addresses are only identity keys.
    guards: [Option<(usize, usize)>; 8],
}
const EMPTY: State = State {
    sdk: None,
    guards: [None; 8],
};

fn state() -> MutexGuard<'static, State> {
    static STATE: Mutex<State> = Mutex::new(EMPTY);
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

#[unsafe(no_mangle)]
pub extern "C" fn dm_stack_alloc_teardown() {
    *state() = EMPTY;
}

fn track(instance: Ptr, start: u64, end: u64, guard: u64, forbidden: usize) {
    let stack = forbidden == 0 && unsafe { dm_stack_region_matches(start, end) } != 0;
    let id = instance.addr();
    let mut state = state();
    let slot = state
        .guards
        .iter()
        .position(|s| s.is_some_and(|(key, _)| key == id))
        .or_else(|| state.guards.iter().position(Option::is_none));
    if let Some(index) = slot {
        state.guards[index] = stack.then_some((id, guard as usize));
    }
}

// Copy the dispatch decision while locked. Both SDK calls and host placement
// can run other code and must happen after the guard is dropped.
fn lookup(instance: Ptr) -> (Sdk, Option<usize>) {
    let mut state = state();
    let sdk = *state.sdk.get_or_insert_with(Sdk::load);
    let guard = state
        .guards
        .iter()
        .flatten()
        .find(|(id, _)| *id == instance.addr())
        .map(|&(_, size)| size);
    (sdk, guard)
}

// Only the two legacy constructors can carry the SDK 0 fixed 36-bit layout.
fn region(start: u64, end: u64) -> (u64, u64) {
    if unsafe { dm_sdk_major() } != 0
        || start != 0x800_0000
        || !matches!(end, 0x8000_0000 | 0x10_0000_0000)
    {
        return (start, end);
    }
    let (mut base, mut size, mut stack, mut capacity) = (0, 0, 0, 0);
    unsafe { dm_guest_regions(&mut base, &mut size, &mut stack, &mut capacity) };
    let (name, lo, len) = if end == 0x8000_0000 {
        (c"stack", stack, capacity)
    } else {
        (c"ASLR", base, size)
    };
    if lo == 0 || len == 0 {
        return (start, end);
    }
    let hi = lo.wrapping_add(len);
    unsafe {
        dm_log(
            c"[dm] sdk0 address space layout: %s allocator -> [%#llx, %#llx)".as_ptr(),
            name.as_ptr(),
            lo,
            hi,
        )
    };
    (lo, hi)
}

unsafe extern "C" fn ctor_c1(instance: Ptr, start: u64, end: u64, guard: u64) {
    let ctor = required(lookup(instance).0.c1, c"AddressSpaceAllocator::C1");
    let (start, end) = region(start, end);
    unsafe { ctor(instance, start, end, guard) };
    track(instance, start, end, guard, 0);
}

unsafe extern "C" fn ctor_c2(instance: Ptr, start: u64, end: u64, guard: u64) {
    let ctor = required(lookup(instance).0.c2, c"AddressSpaceAllocator::C2");
    let (start, end) = region(start, end);
    unsafe { ctor(instance, start, end, guard) };
    track(instance, start, end, guard, 0);
}

unsafe extern "C" fn base_ctor(
    instance: Ptr,
    start: u64,
    end: u64,
    guard: u64,
    forbidden: *const c_void,
    count: usize,
) {
    let ctor = required(lookup(instance).0.base, c"AddressSpaceAllocatorBase::C2");
    unsafe { ctor(instance, start, end, guard, forbidden, count) };
    track(instance, start, end, guard, count);
}

unsafe extern "C" fn alloc_v1(instance: Ptr, size: usize, align: usize) -> u64 {
    let (sdk, guard) = lookup(instance);
    if let Some(guard) = guard {
        return unsafe { dm_stack_alloc(size, align, 0, guard) };
    }
    let alloc = required(sdk.v1, c"AddressSpaceAllocator::AllocateSpace");
    unsafe { alloc(instance, size, align) }
}

unsafe extern "C" fn alloc_v2(instance: Ptr, size: usize, align: usize, offset: usize) -> u64 {
    let (sdk, guard) = lookup(instance);
    if let Some(guard) = guard {
        return unsafe { dm_stack_alloc(size, align, offset, guard) };
    }
    let alloc = required(sdk.v2, c"AddressSpaceAllocatorBase::AllocateSpace(3)");
    unsafe { alloc(instance, size, align, offset) }
}

unsafe extern "C" fn alloc_v3(
    instance: Ptr,
    size: usize,
    align: usize,
    offset: usize,
    random: Random,
) -> u64 {
    let (sdk, guard) = lookup(instance);
    if let Some(guard) = guard {
        return unsafe { dm_stack_alloc(size, align, offset, guard) };
    }
    let alloc = required(sdk.v3, c"AddressSpaceAllocatorBase::AllocateSpace(4)");
    unsafe { alloc(instance, size, align, offset, random) }
}
