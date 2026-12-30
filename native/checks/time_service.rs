//! Compare the real Mach-O registrations and byte-level results of both builds.
use std::{
    collections::BTreeMap,
    ffi::{CStr, c_char, c_void},
    ptr::{null, null_mut},
    sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed},
};

type Text = *const c_char;
type Input = *const u8;
type Output = *mut u8;
type Ref = *const c_void;
#[repr(C)]
struct Entry {
    name: Text,
    handler: Ref,
    reason: Text,
    alias: Text,
}

unsafe extern "C" {
    static __dso_handle: u8;
    fn getsectiondata(header: Input, segment: Text, section: Text, size: *mut usize) -> Input;
}

fn handlers() -> BTreeMap<String, Ref> {
    let names = std::fs::read_to_string(std::env::args().nth(1).unwrap()).unwrap();
    let mut entries = BTreeMap::new();
    let mut size = 0;
    // SAFETY: Each build roots just the time services in swforce. Use the
    // engine's registration layout and look up every complete SDK name.
    unsafe {
        let table = getsectiondata(
            &raw const __dso_handle,
            c"__DATA".as_ptr(),
            c"swforce".as_ptr(),
            &mut size,
        )
        .cast::<Entry>();
        assert!(!table.is_null() && table.is_aligned());
        assert_eq!(size, size_of::<[Entry; 40]>());
        for row in std::slice::from_raw_parts(table, 40) {
            assert!(!row.name.is_null() && !row.reason.is_null());
            assert!(!row.handler.is_null() && row.alias.is_null());
            let name = CStr::from_ptr(row.name).to_str().unwrap();
            assert!(
                entries
                    .insert(name, (row.handler, CStr::from_ptr(row.reason)))
                    .is_none()
            );
        }
    }
    let mut result = BTreeMap::new();
    for line in names.lines() {
        let (label, name) = line.split_once(' ').unwrap();
        let (handler, reason) = entries
            .remove(name)
            .unwrap_or_else(|| panic!("missing {name}"));
        println!("{name} {reason:?}");
        assert!(result.insert(label.to_owned(), handler).is_none());
    }
    assert!(entries.is_empty());
    result
}

const NS: u64 = 1_000_000_000;
static WALL: AtomicU64 = AtomicU64::new(0);
static MONO: AtomicU64 = AtomicU64::new(0);
static GUEST: AtomicUsize = AtomicUsize::new(0);

fn sp() -> usize {
    let ptr;
    unsafe { core::arch::asm!("mov {}, sp", out(reg) ptr, options(nostack, nomem)) };
    ptr
}
#[unsafe(no_mangle)]
extern "C" fn dm_guest_as_contains(addr: usize) -> i32 {
    i32::from(addr.abs_diff(GUEST.load(Relaxed)) < 65536)
}

#[unsafe(no_mangle)]
extern "C" fn test_clock_gettime_nsec_np(id: u32) -> u64 {
    assert_eq!(dm_guest_as_contains(sp()), 0);
    match id {
        0 => WALL.load(Relaxed),
        // Advance between paired reads to exercise midpoint rounding.
        6 => MONO.fetch_add(137, Relaxed),
        _ => panic!("unexpected clock {id}"),
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn test_clock_gettime(id: u32, out: *mut [i64; 2]) -> i32 {
    let ns = test_clock_gettime_nsec_np(id);
    unsafe { out.write([(ns / NS) as i64, (ns % NS) as i64]) };
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn test_time(out: *mut i64) -> i64 {
    let seconds = (test_clock_gettime_nsec_np(0) / NS) as i64;
    if !out.is_null() {
        unsafe { out.write(seconds) };
    }
    seconds
}

#[unsafe(no_mangle)]
unsafe extern "C" fn guest_sym(name: Text) -> Ref {
    let name = unsafe { CStr::from_ptr(name) };
    assert_eq!(name, c"_ZN2nn4time6detail39ClaimPeriodicBenefitWithUserSystemClockEPNS0_27PeriodicBenefitClaimContextERKNS0_13ClockSnapshotERKNS_8TimeSpanES9_PKNS0_25CheckCalendarTimeCallbackE");
    claim as Ref
}

unsafe extern "C" fn claim(
    ctx: Output,
    snap: Input,
    penalty: *const i64,
    limit: *const i64,
    callback: Ref,
) -> u64 {
    assert_eq!(dm_guest_as_contains(sp()), 0);
    assert_eq!(callback, snap.cast());
    unsafe {
        ctx.write(*snap.add(0xcd));
        (*penalty - *limit) as u64
    }
}

// Leave trailing sentinels on byte outputs and align the SDK's C structures.
#[repr(align(8))]
struct Bytes<const N: usize>([u8; N]);

fn main() {
    let table = handlers();
    macro_rules! hook {
        ($label:expr, ($($ty:ty),*) -> $ret:ty) => {
            std::mem::transmute::<Ref, unsafe extern "C" fn($($ty),*) -> $ret>(table[$label])
        };
    }
    let mut previous = [0u8; 0xd0];
    // SAFETY: The scalar signatures follow hle_time.c. Every handler runs
    // through its registered stack shim with live, correctly sized buffers.
    unsafe {
        assert_eq!(hook!("Initialize", () -> u32)(), 0);
        assert_eq!(hook!("IsInitialized", () -> i32)(), 1);
        assert_eq!(hook!("NetAccurate", () -> u32)(), 0);
        for i in 0..512usize {
            GUEST.store(if i % 2 == 0 { 0 } else { sp() }, Relaxed);
            let seed = (i as u32).wrapping_mul(0x9e37_79b9);
            let elapsed = i as u64 * 7_122_331_679;
            let step = match i % 8 {
                0 => 0,
                1 => 1_499_999_999,
                2 => 1_500_010_000,
                3 => -1_500_000_000,
                4 => -3_600_000_000_000,
                5 => 86_400_000_000_000,
                _ => (i64::from(seed) - 2_147_483_648) * 1_000_000,
            };
            WALL.store(
                (1_710_053_999 * NS + 999_999_893 + elapsed)
                    .checked_add_signed(step)
                    .unwrap(),
                Relaxed,
            );
            MONO.store(1_000 * NS + elapsed, Relaxed);

            hook!("AdjUserAdjust", () -> ())();
            hook!("AdjNetAdjust", () -> ())();
            for label in ["now", "net_now", "adj_now", "adj_net_now", "SteadyClockNow"] {
                println!("{label} {}", hook!(label, () -> i64)());
            }
            for label in ["GetCurrentTime", "AdjGetCurrentTime", "NetNow", "AdjNetNow"] {
                let mut value = [-1i64; 2];
                assert_eq!(hook!(label, (*mut i64) -> u32)(value.as_mut_ptr()), 0);
                println!("{label} {value:?}");
            }
            for label in [
                "StdTimespec",
                "AdjTimespec",
                "NetTimespec",
                "AdjNetTimespec",
                "MonoTimespec",
            ] {
                let mut ts = [-1i64; 3];
                assert_eq!(hook!(label, (*mut i64) -> i32)(ts.as_mut_ptr()), 0);
                println!("{label} {ts:?}");
            }
            for label in [
                "GetContext",
                "AdjContext",
                "NetContext",
                "AdjNetContext",
                "SteadyNow",
                "SteadyNowFn",
                "AutoCorrUpdated",
                "LocName",
            ] {
                let mut out = Bytes([0xa5; 40]);
                assert_eq!(hook!(label, (Output) -> u32)(out.0.as_mut_ptr()), 0);
                println!("{label} {:?}", out.0);
            }
            let mut zone = [0x55; 36];
            let mut point = Bytes([0x5a; 32]);
            assert_eq!(
                hook!("LocUpdated", (Output, Output) -> u32)(
                    zone.as_mut_ptr(),
                    point.0.as_mut_ptr()
                ),
                0
            );
            println!("{zone:?} {:?}", point.0);
            let mut rule = Bytes([0xcd; 0x4000]);
            let name = match i % 3 {
                0 => null(),
                1 => zone.as_ptr().cast(),
                _ => c"0123456789012345678901234567890123456789".as_ptr(),
            };
            assert_eq!(
                hook!("LoadRule", (Output, Text) -> u32)(rule.0.as_mut_ptr(), name),
                0
            );

            // Include both sides of the 2024 New York DST boundaries,
            // leap day, pre-epoch timestamps and dates beyond 2038.
            let seconds = match i % 16 {
                0 => -1,
                1 => 0,
                2 => 951_782_400,
                3 => 1_710_053_999,
                4 => 1_710_054_000,
                5 => 1_730_613_599,
                6 => 1_730_613_600,
                _ => i64::from(seed) * 2 - 2_208_988_800,
            };
            assert_eq!(hook!("to_time_t", (*const i64) -> i64)(&seconds), seconds);
            let mut date = Bytes([0x55; 16]);
            let mut info = Bytes([0xa5; 32]);
            let d = date.0.as_mut_ptr();
            let extra = info.0.as_mut_ptr();
            assert_eq!(
                hook!("ToCalendarTime", (Output, Output, *const i64) -> u32)(d, extra, &seconds),
                0
            );
            println!("{:?} {:?}", date.0, info.0);
            date.0.fill(0x77);
            info.0.fill(0x33);
            let rule_ptr = rule.0.as_ptr().cast();
            let opt_date = if i % 5 == 0 {
                null_mut()
            } else {
                date.0.as_mut_ptr()
            };
            let opt_info = if i % 7 == 0 {
                null_mut()
            } else {
                info.0.as_mut_ptr()
            };
            assert_eq!(
                hook!("ToCalendarTimeRule", (Output, Output, *const i64, Ref) -> u32)(
                    opt_date, opt_info, &seconds, rule_ptr
                ),
                0
            );
            println!("{:?} {:?}", date.0, info.0);
            if i % 3 == 0 {
                date.0[2..6].copy_from_slice(&seed.to_le_bytes());
            }
            println!(
                "utc {}",
                hook!("ToPosixUtc", (Input) -> i64)(date.0.as_ptr())
            );
            let n = (i % 4) as i32 - 1;
            for explicit in [false, true] {
                let mut count = -7;
                let mut out = [-9i64; 3];
                let c = if i % 11 == 0 {
                    null_mut()
                } else {
                    &raw mut count
                };
                let o = if i % 13 == 0 {
                    null_mut()
                } else {
                    out.as_mut_ptr()
                };
                let status = if explicit {
                    hook!("ToPosixTimeRule", (*mut i32, *mut i64, i32, Input, Ref) -> u32)(
                        c,
                        o,
                        n,
                        date.0.as_ptr(),
                        rule_ptr,
                    )
                } else {
                    hook!("ToPosixTime", (*mut i32, *mut i64, i32, Input) -> u32)(
                        c,
                        o,
                        n,
                        date.0.as_ptr(),
                    )
                };
                assert_eq!(status, 0);
                println!("{count} {out:?}");
            }
            assert!(rule.0.iter().all(|&b| b == 0xcd));

            for label in ["Snapshot", "AdjSnapshot"] {
                let mut snap = Bytes([0x93; 0xd8]);
                assert_eq!(hook!(label, (Output) -> u32)(snap.0.as_mut_ptr()), 0);
                println!("{label} {:?}", snap.0);
                let b = snap.0.as_ptr();
                let mut ctx = 0u8;
                let reward = hook!("ClaimBenefit", (Output, Input, *const i64, *const i64, Ref) -> u64)(
                    &mut ctx,
                    b,
                    &seconds,
                    &i64::from(seed),
                    b.cast(),
                );
                println!("claim {reward} {ctx}");

                // Imported snapshots can be unaligned. Vary source IDs,
                // automatic correction, and whether a network time exists.
                let mut old = Bytes([0u8; 0xd1]);
                let a = &mut old.0[1..];
                a.copy_from_slice(&previous);
                a[0x98 + i % 16] ^= u8::from(seed & 0x4000 != 0);
                a[0x10 + (i / 4) % 16] ^= u8::from(seed & 0x8000 != 0);
                if i & 4 != 0 {
                    a[0x48..0x50].fill(0);
                }
                a[0xcc] = (i & 8) as u8;
                snap.0[0xcc] = (i & 16) as u8;
                if i & 32 != 0 {
                    snap.0[0x48..0x50].fill(0);
                }
                let mut span = i64::MIN;
                let success = hook!("SpanBetween", (*mut i64, Input, Input) -> u32)(
                    &mut span,
                    a.as_ptr(),
                    snap.0.as_ptr(),
                );
                let delta = hook!("UserDiff", (Input, Input) -> i64)(a.as_ptr(), snap.0.as_ptr());
                println!("diff {success} {span} {delta}");
                if label == "AdjSnapshot" {
                    previous.copy_from_slice(&snap.0[..0xd0]);
                }
            }
        }

        // All four context readers share the same adjustment history.
        // Race them after a wall-clock step and check for torn updates.
        GUEST.store(0, Relaxed);
        WALL.fetch_add(12 * 3600 * NS, Relaxed);
        let start = std::sync::Barrier::new(4);
        std::thread::scope(|scope| {
            let mut threads = Vec::new();
            for label in ["GetContext", "AdjContext", "NetContext", "AdjNetContext"] {
                let reader = hook!(label, (Output) -> u32);
                let start = &start;
                threads.push(scope.spawn(move || {
                    start.wait();
                    let mut first = Bytes([0; 32]);
                    assert_eq!(reader(first.0.as_mut_ptr()), 0);
                    for _ in 0..128 {
                        let mut next = Bytes([0xa5; 32]);
                        assert_eq!(reader(next.0.as_mut_ptr()), 0);
                        assert_eq!(next.0, first.0);
                    }
                    first.0
                }));
            }
            let expected = threads.pop().unwrap().join().unwrap();
            for thread in threads {
                assert_eq!(thread.join().unwrap(), expected);
            }
            println!("shared context {expected:?}");
        });
    }
}
