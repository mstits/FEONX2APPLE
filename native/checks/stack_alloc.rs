//! Resolve both implementations through their actual Mach-O tables and
//! exercise them with the same synthetic SDK, without allocating guest memory.
use std::{
    cell::Cell,
    ffi::{CStr, c_char, c_void},
    ptr::{null, null_mut},
    sync::atomic::{AtomicI32, AtomicUsize, Ordering::Relaxed},
};

type Ptr = *mut c_void;
type Random = Option<extern "C" fn(u64) -> u64>;
const NAMES: [&CStr; 6] = [
    c"_ZN2nn2os6detail21AddressSpaceAllocatorC1Emmm",
    c"_ZN2nn2os6detail21AddressSpaceAllocatorC2Emmm",
    c"_ZN2nn2os6detail25AddressSpaceAllocatorBaseImmEC2EmmmPKNS1_36AddressSpaceAllocatorForbiddenRegionEm",
    c"_ZN2nn2os6detail21AddressSpaceAllocator13AllocateSpaceEmm",
    c"_ZN2nn2os6detail25AddressSpaceAllocatorBaseImmE13AllocateSpaceEmmm",
    c"_ZN2nn2os6detail25AddressSpaceAllocatorBaseImmE13AllocateSpaceEmmmPFmmE",
];

#[repr(C)]
struct Entry {
    name: *const c_char,
    handler: Ptr,
    reason: *const c_char,
    alias: *const c_char,
}
unsafe extern "C" {
    static __dso_handle: u8;
    fn getsectiondata(
        header: *const u8,
        segment: *const c_char,
        section: *const c_char,
        len: *mut usize,
    ) -> *const Entry;
    fn dm_stack_alloc_teardown();
}

fn handlers() -> [Ptr; 6] {
    let mut len = 0;
    let mut result: [Ptr; 6] = [null_mut(); 6];
    let mut reasons = [c""; 6];
    // SAFETY: the two executables contain only this unit's registrations.
    unsafe {
        let p = getsectiondata(
            &raw const __dso_handle,
            c"__DATA".as_ptr(),
            c"swforce".as_ptr(),
            &mut len,
        );
        assert!(p.is_aligned() && !p.is_null());
        assert_eq!(len, 6 * size_of::<Entry>());
        for reg in std::slice::from_raw_parts(p, 6) {
            assert!(reg.alias.is_null() && !reg.handler.is_null());
            assert!(!reg.name.is_null() && !reg.reason.is_null());
            let name = CStr::from_ptr(reg.name);
            let index = NAMES.iter().position(|&n| n == name).unwrap();
            assert!(result[index].is_null());
            result[index] = reg.handler;
            reasons[index] = CStr::from_ptr(reg.reason);
        }
    }
    for (name, reason) in NAMES.iter().zip(reasons) {
        println!("{name:?} {reason:?}");
    }
    result
}

const BASE: u64 = 0x70_0000_0000;
const END: u64 = BASE + 0x1000_0000;
static MAJOR: AtomicI32 = AtomicI32::new(16);
static LOOKUPS: AtomicUsize = AtomicUsize::new(0);
thread_local! {
    static ANCHOR: Cell<usize> = const {Cell::new(0)};
}

fn sp() -> usize {
    let value: usize;
    unsafe { core::arch::asm!("mov {}, sp", out(reg) value, options(nostack, nomem)) };
    value
}
#[unsafe(no_mangle)]
extern "C" fn dm_guest_as_contains(addr: usize) -> i32 {
    let anchor = ANCHOR.get();
    i32::from(anchor != 0 && anchor.abs_diff(addr) < 65536)
}
#[unsafe(no_mangle)]
extern "C" fn dm_sdk_major() -> i32 {
    MAJOR.load(Relaxed)
}
#[unsafe(no_mangle)]
extern "C" fn dm_guest_regions(aslr: &mut u64, size: &mut u64, stack: &mut u64, n: &mut u64) {
    (*aslr, *size, *stack, *n) = (BASE / 2, BASE / 2, BASE, END - BASE);
}
#[unsafe(no_mangle)]
extern "C" fn dm_stack_region_matches(start: u64, end: u64) -> i32 {
    i32::from(start == BASE && end == END)
}
#[unsafe(no_mangle)]
extern "C" fn dm_stack_alloc(size: u64, align: u64, off: u64, guard: u64) -> u64 {
    assert_eq!(dm_guest_as_contains(sp()), 0, "missed guarded stack switch");
    placed(size, align, off, guard)
}
fn placed(size: u64, align: u64, off: u64, guard: u64) -> u64 {
    BASE ^ size.rotate_left(7) ^ align.rotate_left(19) ^ off.rotate_left(33) ^ guard
}

extern "C" fn ctor<const ID: u8>(_: Ptr, start: u64, end: u64, guard: u64) {
    if MAJOR.load(Relaxed) != 16 {
        println!("ctor{ID} {start:x} {end:x} {guard:x}");
    }
}
extern "C" fn base_ctor(_: Ptr, start: u64, end: u64, guard: u64, forbidden: Ptr, count: usize) {
    assert_eq!(forbidden.is_null(), count == 0);
    println!("base {start:x} {end:x} {guard:x} {count}");
}
extern "C" fn v1(_: Ptr, size: u64, align: u64) -> u64 {
    size.rotate_left(5) ^ align ^ 1
}
extern "C" fn v2(p: Ptr, size: u64, align: u64, off: u64) -> u64 {
    v1(p, size, align) ^ off.rotate_left(41) ^ 2
}
extern "C" fn v3(p: Ptr, size: u64, align: u64, off: u64, rng: Random) -> u64 {
    v2(p, size, align, off) ^ rng.map_or(3, |f| f(size))
}
extern "C" fn random(size: u64) -> u64 {
    !size
}

// Return the implementation from the second module only. The first
// lookup after teardown has to revisit both modules for each symbol.
static MODULES: [usize; 2] = [0, 1];
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_sdk_modules(out: *mut Ptr, max: i32) -> i32 {
    assert!(max >= 2);
    unsafe {
        out.cast::<[Ptr; 2]>().write(
            MODULES
                .each_ref()
                .map(|m| std::ptr::from_ref(m).cast_mut().cast()),
        )
    };
    2
}
#[unsafe(no_mangle)]
unsafe extern "C" fn module_sym(module: Ptr, name: *const c_char) -> Ptr {
    LOOKUPS.fetch_add(1, Relaxed);
    if module.addr() == MODULES.as_ptr().addr() {
        return null_mut();
    }
    assert_eq!(module.addr(), MODULES.as_ptr().wrapping_add(1).addr());
    let name = unsafe { CStr::from_ptr(name) };
    let index = NAMES.iter().position(|&n| n == name).unwrap();
    [
        ctor::<1> as Ptr,
        ctor::<2> as Ptr,
        base_ctor as Ptr,
        v1 as Ptr,
        v2 as Ptr,
        v3 as Ptr,
    ][index]
}

fn main() {
    let entries = handlers();
    // SAFETY: each signature corresponds to its mangled name in hle_stack_alloc.c.
    macro_rules! get {
        ($i:expr, $sig:ty) => {
            unsafe { std::mem::transmute::<Ptr, $sig>(entries[$i]) }
        };
    }
    type Ctor = unsafe extern "C" fn(Ptr, u64, u64, u64);
    let ctors = [get!(0, Ctor), get!(1, Ctor)];
    let base = get!(
        2,
        unsafe extern "C" fn(Ptr, u64, u64, u64, *const c_void, usize)
    );
    let a = get!(3, unsafe extern "C" fn(Ptr, u64, u64) -> u64);
    let b = get!(4, unsafe extern "C" fn(Ptr, u64, u64, u64) -> u64);
    let c = get!(5, unsafe extern "C" fn(Ptr, u64, u64, u64, Random) -> u64);
    let mut objects = [0u64; 9];
    for i in 0..512u64 {
        ANCHOR.set(if i & 1 != 0 { sp() } else { 0 });
        MAJOR.store(if i % 8 < 2 { 0 } else { 22 }, Relaxed);
        let ptr = objects.as_mut_ptr().cast();
        let guard = [0, 4096, 0x10000, u64::MAX][(i as usize / 2) % 4];
        let size = i.wrapping_mul(0xfef0_ffff_ffff_ffff);
        let align = 1 << (i % 64);
        let off = i * 4093;
        let rng: Random = if i % 3 == 0 { None } else { Some(random) };
        unsafe {
            dm_stack_alloc_teardown();
            assert_eq!(a(ptr, size, align), v1(ptr, size, align));
            for (j, obj) in objects.iter_mut().enumerate() {
                let p = std::ptr::from_mut(obj).cast();
                ctors[j % 2](p, BASE, END, guard);
                let value = c(p, size, align, off, rng);
                let expected = if j == 8 {
                    v3(p, size, align, off, rng)
                } else {
                    placed(size, align, off, guard)
                };
                assert_eq!(value, expected);
            }
            let (start, end) = match i % 5 {
                0 => (0x8000000, 0x80000000),
                1 => (0x8000000, 0x1000000000),
                2 => (BASE, END),
                3 => (BASE, END - 1),
                _ => (u64::MAX, 0),
            };
            ctors[i as usize % 2](ptr, start, end, !guard);
            println!(
                "{} {} {}",
                a(ptr, size, align),
                b(ptr, size, align, off),
                c(ptr, size, align, off, rng)
            );
            let count = (i % 3) as usize;
            base(
                ptr,
                BASE,
                END,
                size,
                if count == 0 { null() } else { ptr },
                count,
            );
            println!("{}", c(ptr, size, align, off, rng));
        }
        assert_eq!(LOOKUPS.load(Relaxed), (i as usize + 1) * 12);
    }
    ANCHOR.set(0);
    unsafe { dm_stack_alloc_teardown() };

    // Eight independent clients race the first symbol resolution and then
    // repeatedly reconstruct their own allocator with changing guards.
    MAJOR.store(16, Relaxed);
    let barrier = std::sync::Barrier::new(8);
    std::thread::scope(|scope| {
        for (j, obj) in objects.iter_mut().take(8).enumerate() {
            let gate = &barrier;
            scope.spawn(move || {
                let ptr = std::ptr::from_mut(obj).cast();
                gate.wait();
                for n in 0..256 {
                    let guard = n * 4096 + j as u64;
                    unsafe {
                        ctors[j % 2](ptr, BASE, END, guard);
                        assert_eq!(a(ptr, n, 4096), placed(n, 4096, 0, guard));
                    }
                }
            });
        }
    });
    assert_eq!(LOOKUPS.load(Relaxed), 513 * 12);
    unsafe { dm_stack_alloc_teardown() };
}
