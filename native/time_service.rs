// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! User and network time share the host wall clock. The SDK steady clock
//! follows the host monotonic clock and keeps running during guest pauses.
use crate::force::{Entry, service};
use std::{
    ffi::{CStr, c_char, c_void},
    ptr::{null, null_mut},
    sync::{Mutex, Once, OnceLock},
};

const NS: i64 = 1_000_000_000;
const EPOCH: i64 = 946_684_800; // 2000-01-01 UTC
const CLOCK_REALTIME: u32 = 0;
const CLOCK_MONOTONIC: u32 = 6;
const UTF8: u32 = 0x0800_0100;
type Location = [u8; 36];
type Ref = *const c_void;

#[repr(C)]
#[derive(Default)]
struct Timespec {
    seconds: i64,
    nanos: i64,
}

// arm64 Darwin struct tm.
#[repr(C)]
#[derive(Default)]
struct Tm {
    second: i32,
    minute: i32,
    hour: i32,
    day: i32,
    month: i32,
    year: i32,
    weekday: i32,
    yearday: i32,
    dst: i32,
    offset: i64,
    zone: *const c_char,
}

unsafe extern "C" {
    fn dm_log(format: *const c_char, ...);
    fn guest_sym(name: *const c_char) -> *mut c_void;
    fn getenv(name: *const c_char) -> *mut c_char;
    fn strtoll(value: *const c_char, end: *mut *mut c_char, base: i32) -> i64;
    fn clock_gettime_nsec_np(clock: u32) -> u64;
    fn clock_gettime(clock: u32, ts: *mut Timespec) -> i32;
    fn time(out: *mut i64) -> i64;
    fn localtime_r(now: *const i64, out: *mut c_void) -> *mut c_void;
    fn mktime(tm: *mut Tm) -> i64;
    fn timegm(tm: *mut c_void) -> i64;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFTimeZoneCopySystem() -> Ref;
    fn CFTimeZoneGetName(zone: Ref) -> Ref;
    fn CFTimeZoneCreateWithName(allocator: Ref, name: Ref, abbreviations: u8) -> Ref;
    fn CFStringCreateWithCString(allocator: Ref, text: *const c_char, encoding: u32) -> Ref;
    fn CFStringGetCString(value: Ref, buf: *mut c_char, len: isize, encoding: u32) -> u8;
    fn CFRelease(object: Ref);
}

// The SDK accepts IANA location names and UTC, but no POSIX rules or
// abbreviations. An invalid TZ falls back to the system zone.
unsafe fn location_name_from_tz(tz: *const c_char) -> Option<Location> {
    if tz.is_null() {
        return None;
    }
    let raw = unsafe { CStr::from_ptr(tz) }.to_bytes();
    let mut name = raw.strip_prefix(b":").unwrap_or(raw);
    if let Some(at) = name.windows(9).rposition(|w| w == b"zoneinfo/") {
        name = &name[at + 9..];
    }
    if name.len() >= 36 || name.starts_with(b"/") || name.windows(2).any(|w| w == b"..") {
        return None;
    }
    let mut out = [0; 36];
    out[..name.len()].copy_from_slice(name);
    if name == b"UTC" {
        return Some(out);
    }
    if !name.contains(&b'/') {
        return None;
    }
    // SAFETY: out is NUL-terminated. Release both owned CF objects after
    // validating the exact name without abbreviation expansion.
    unsafe {
        let text = CFStringCreateWithCString(null(), out.as_ptr().cast(), UTF8);
        if text.is_null() {
            return None;
        }
        let zone = CFTimeZoneCreateWithName(null(), text, 0);
        CFRelease(text);
        if zone.is_null() {
            return None;
        }
        CFRelease(zone);
    }
    Some(out)
}

fn location() -> Location {
    // SAFETY: Read the current override on every call. The CF zone owns
    // its borrowed name until we finish copying it.
    unsafe {
        if let Some(name) = location_name_from_tz(getenv(c"TZ".as_ptr())) {
            return name;
        }
        let zone = CFTimeZoneCopySystem();
        if !zone.is_null() {
            let name = CFTimeZoneGetName(zone);
            let mut out = [0u8; 36];
            let copied = !name.is_null()
                && CFStringGetCString(name, out.as_mut_ptr().cast(), out.len() as isize, UTF8) != 0;
            CFRelease(zone);
            if copied
                && let Some(end) = out.iter().position(|&b| b == 0)
                && out[..end].contains(&b'/')
            {
                out[end..].fill(0);
                return out;
            }
        }
    }
    // GMT and UTC both use the SDK's UTC spelling.
    let mut utc = [0; 36];
    utc[..3].copy_from_slice(b"UTC");
    utc
}

unsafe extern "C" fn get_location(out: *mut u8) -> u32 {
    unsafe { out.cast::<Location>().write_unaligned(location()) };
    0
}

extern "C" fn initialize() -> u32 {
    0
}
extern "C" fn initialized() -> i32 {
    1
}
extern "C" fn adjust() {} // No private adjustable-clock copy to refresh.
extern "C" fn accurate() -> u32 {
    0 // The host does not report when it last synchronized.
}

fn fixed_time() -> i64 {
    static FIXED: OnceLock<i64> = OnceLock::new();
    *FIXED.get_or_init(|| unsafe {
        let raw = getenv(c"DM_FIXED_TIME".as_ptr());
        if raw.is_null() {
            return -1;
        }
        let value = strtoll(raw, null_mut(), 0);
        if value >= 0 {
            dm_log(
                c"[dm] DM_FIXED_TIME=%lld: the user clock returns a fixed value".as_ptr(),
                value,
            );
        }
        value
    })
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Point {
    seconds: i64,
    source: [u8; 16],
}
impl Point {
    fn new(seconds: i64) -> Self {
        Self {
            seconds,
            source: *b"dmhost-steady-02",
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Context {
    offset: i64,
    point: Point,
}

struct Sample {
    wall_ns: i64,
    steady_ns: i64,
}

// Anchor once per process. Across processes this makes steady time follow
// elapsed wall time, while wall corrections cannot move a running clock.
static BASE: OnceLock<i64> = OnceLock::new();

fn sample(fixed: i64) -> Sample {
    let (before, wall, after) = unsafe {
        (
            clock_gettime_nsec_np(CLOCK_MONOTONIC),
            clock_gettime_nsec_np(CLOCK_REALTIME) as i64,
            clock_gettime_nsec_np(CLOCK_MONOTONIC),
        )
    };
    let mono = before.wrapping_add(after.wrapping_sub(before) / 2) as i64;
    let steady_ns = if fixed >= 0 {
        mono
    } else {
        let base = *BASE.get_or_init(|| wall.saturating_sub(EPOCH * NS).max(0).wrapping_sub(mono));
        mono.wrapping_add(base).max(0)
    };
    Sample {
        wall_ns: wall,
        steady_ns,
    }
}

fn steady_ns() -> i64 {
    let fixed = fixed_time();
    let base = if fixed >= 0 {
        0
    } else if let Some(&base) = BASE.get() {
        base
    } else {
        return sample(fixed).steady_ns;
    };
    let mono = unsafe { clock_gettime_nsec_np(CLOCK_MONOTONIC) } as i64;
    mono.wrapping_add(base).max(0)
}

extern "C" fn steady_now() -> i64 {
    steady_ns() / NS
}
unsafe extern "C" fn steady_point(out: *mut u8) -> u32 {
    unsafe {
        out.cast::<Point>()
            .write_unaligned(Point::new(steady_now()))
    };
    0
}
unsafe extern "C" fn mono_timespec(out: *mut i64) -> i32 {
    let ns = steady_ns();
    unsafe { out.cast::<[i64; 2]>().write_unaligned([ns / NS, ns % NS]) };
    0
}

extern "C" fn wall_now() -> i64 {
    let fixed = fixed_time();
    if fixed >= 0 {
        fixed
    } else {
        unsafe { time(null_mut()) }
    }
}
unsafe extern "C" fn current(out: *mut i64) -> u32 {
    unsafe { out.write_unaligned(wall_now()) };
    0
}
unsafe extern "C" fn network(out: *mut i64) -> u32 {
    static LOG: Once = Once::new();
    let value = wall_now();
    unsafe { out.write_unaligned(value) };
    LOG.call_once(|| unsafe {
        dm_log(
            c"[dm] time: the network clock's first read: %lld (the host's clock)".as_ptr(),
            value,
        )
    });
    0
}
unsafe extern "C" fn to_time_t(input: *const i64) -> i64 {
    unsafe { input.read_unaligned() }
}
unsafe extern "C" fn real_timespec(out: *mut i64) -> i32 {
    let mut ts = Timespec {
        seconds: fixed_time(),
        nanos: 0,
    };
    if ts.seconds < 0 {
        unsafe { clock_gettime(CLOCK_REALTIME, &mut ts) };
    }
    unsafe { out.cast::<Timespec>().write_unaligned(ts) };
    0
}

// Keep the sampled instant and its adjustment history coherent across
// readers. The initial context uses epoch origin zero so a reboot does not
// invalidate earlier saves. A fixed user clock keeps its original context.
fn read_context(fixed: i64) -> (Context, Sample) {
    static CONTEXT: Mutex<Option<Context>> = Mutex::new(None);
    let mut state = CONTEXT.lock().unwrap_or_else(|e| e.into_inner());
    let sample = sample(fixed);
    let steady = sample.steady_ns / NS;
    let offset = if fixed >= 0 {
        fixed.wrapping_sub(steady)
    } else {
        let delta = sample.wall_ns.wrapping_sub(sample.steady_ns);
        delta.saturating_add(delta.signum() * (NS / 2)) / NS
    };
    if let Some(previous) = *state {
        if fixed >= 0 || previous.offset.abs_diff(offset) <= 1 {
            return (previous, sample);
        }
        unsafe {
            dm_log(c"[dm] time: host clock moved %+lld s against the steady clock, new user clock context".as_ptr(), offset.wrapping_sub(previous.offset));
        }
    }
    let origin = if fixed >= 0 || state.is_some() {
        steady
    } else {
        0
    };
    let context = Context {
        offset,
        point: Point::new(origin),
    };
    *state = Some(context);
    (context, sample)
}

unsafe extern "C" fn context(out: *mut u8) -> u32 {
    unsafe {
        out.cast::<Context>()
            .write_unaligned(read_context(fixed_time()).0)
    };
    0
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Calendar {
    year: i16,
    month: i8,
    day: i8,
    hour: i8,
    minute: i8,
    second: i8,
    // A guest filling individual fields may leave this byte uninitialized.
    pad: std::mem::MaybeUninit<i8>,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Info {
    weekday: u32,
    yearday: u32,
    zone: [u8; 8],
    dst: u32,
    offset: i32,
}

impl Calendar {
    fn tm(self) -> Tm {
        Tm {
            year: i32::from(self.year) - 1900,
            month: i32::from(self.month) - 1,
            day: self.day.into(),
            hour: self.hour.into(),
            minute: self.minute.into(),
            second: self.second.into(),
            ..Tm::default()
        }
    }
}

fn calendar(seconds: i64) -> (Calendar, Info) {
    static LOG: Once = Once::new();
    let mut tm = Tm::default();
    // SAFETY: localtime_r fills the local Darwin tm. Its zone, if present,
    // is a NUL-terminated abbreviation owned by libSystem.
    unsafe { localtime_r(&seconds, (&raw mut tm).cast()) };
    let year = tm.year.wrapping_add(1900);
    let month = tm.month + 1;
    LOG.call_once(|| unsafe {
        let zone = if tm.zone.is_null() { c"?".as_ptr() } else { tm.zone };
        dm_log(
            c"[dm] ToCalendarTime: first conversion %lld → %04d-%02d-%02d %02d:%02d (time zone %s, offset %ld s)".as_ptr(),
            seconds, year, month, tm.day, tm.hour, tm.minute, zone, tm.offset,
        );
    });
    let abbrev = if tm.zone.is_null() {
        b"UTC".as_slice()
    } else {
        unsafe { CStr::from_ptr(tm.zone) }.to_bytes()
    };
    let mut zone = [0; 8];
    let n = abbrev.len().min(7);
    zone[..n].copy_from_slice(&abbrev[..n]);
    let date = Calendar {
        year: year as i16,
        month: month as i8,
        day: tm.day as i8,
        hour: tm.hour as i8,
        minute: tm.minute as i8,
        second: tm.second as i8,
        pad: std::mem::MaybeUninit::new(0),
    };
    let info = Info {
        weekday: tm.weekday as u32,
        yearday: tm.yearday as u32,
        zone,
        dst: u32::from(tm.dst > 0),
        offset: tm.offset as i32,
    };
    (date, info)
}

unsafe extern "C" fn to_calendar(date: *mut Calendar, info: *mut Info, input: *const i64) -> u32 {
    let (c, i) = calendar(unsafe { input.read_unaligned() });
    if !date.is_null() {
        unsafe { date.write_unaligned(c) };
    }
    if !info.is_null() {
        unsafe { info.write_unaligned(i) };
    }
    0
}

unsafe extern "C" fn load_rule(_dest: *mut c_void, name: *const c_char) -> u32 {
    let name = if name.is_null() { c"?".as_ptr() } else { name };
    unsafe {
        dm_log(
            c"[dm] time::LoadTimeZoneRule %.36s (host time zone used instead)".as_ptr(),
            name,
        )
    };
    0
}

unsafe extern "C" fn to_calendar_rule(
    date: *mut Calendar,
    info: *mut Info,
    input: *const i64,
    _rule: Ref,
) -> u32 {
    unsafe { to_calendar(date, info, input) }
}

unsafe extern "C" fn to_posix(
    count: *mut i32,
    out: *mut i64,
    capacity: i32,
    input: *const Calendar,
) -> u32 {
    let mut tm = unsafe { input.read_unaligned() }.tm();
    tm.dst = -1;
    let seconds = unsafe { mktime(&mut tm) };
    if !count.is_null() {
        unsafe { count.write_unaligned(i32::from(capacity > 0)) };
    }
    if capacity > 0 && !out.is_null() {
        unsafe { out.write_unaligned(seconds) };
    }
    0
}

unsafe extern "C" fn to_posix_rule(
    count: *mut i32,
    out: *mut i64,
    capacity: i32,
    input: *const Calendar,
    _rule: Ref,
) -> u32 {
    unsafe { to_posix(count, out, capacity, input) }
}
unsafe extern "C" fn to_utc(input: *const Calendar) -> i64 {
    let mut tm = unsafe { input.read_unaligned() }.tm();
    unsafe { timegm((&raw mut tm).cast()) }
}

// No implicit padding can reach guest memory. Each clock pair is ordered
// [user, network], with identical values in this offline implementation.
#[repr(C)]
struct Snapshot {
    contexts: [Context; 2],
    seconds: [i64; 2],
    dates: [Calendar; 2],
    info: [Info; 2],
    steady: Point,
    location: Location,
    automatic: u8,
    kind: u8,
    reserved: [u8; 2],
}

const _: () = {
    assert!(size_of::<Tm>() == 56 && std::mem::offset_of!(Tm, offset) == 40);
    assert!(size_of::<Point>() == 24 && size_of::<Context>() == 32);
    assert!(size_of::<Calendar>() == 8 && size_of::<Info>() == 24);
    assert!(size_of::<Snapshot>() == 0xd0);
    assert!(std::mem::offset_of!(Snapshot, steady) == 0x90);
    assert!(std::mem::offset_of!(Snapshot, kind) == 0xcd);
};

fn make_snapshot(kind: u8) -> Snapshot {
    let fixed = fixed_time();
    let (context, sample) = read_context(fixed);
    let seconds = if fixed >= 0 {
        fixed
    } else {
        sample.wall_ns / NS
    };
    let (date, info) = calendar(seconds);
    Snapshot {
        contexts: [context; 2],
        seconds: [seconds; 2],
        dates: [date; 2],
        info: [info; 2],
        steady: Point::new(sample.steady_ns / NS),
        location: location(),
        automatic: 0,
        kind,
        reserved: [0; 2],
    }
}

unsafe extern "C" fn snapshot(out: *mut u8) -> u32 {
    unsafe { out.cast::<Snapshot>().write_unaligned(make_snapshot(1)) };
    0
}
unsafe extern "C" fn adjustable_snapshot(out: *mut u8) -> u32 {
    unsafe { out.cast::<Snapshot>().write_unaligned(make_snapshot(2)) };
    0
}

fn difference(first: i64, second: i64) -> i64 {
    second.wrapping_sub(first).wrapping_mul(NS)
}

// Read only the requested fields, including for imported, unaligned saves.
// The span result is a boolean. A failed comparison must leave out untouched.
unsafe extern "C" fn span_between(out: *mut i64, a: *const u8, b: *const u8) -> u32 {
    let (a, b) = (a.cast::<Snapshot>(), b.cast::<Snapshot>());
    unsafe {
        let first = (&raw const (*a).steady.source).read_unaligned();
        let second = (&raw const (*b).steady.source).read_unaligned();
        let span = if first == second {
            difference(
                (&raw const (*a).steady.seconds).read_unaligned(),
                (&raw const (*b).steady.seconds).read_unaligned(),
            )
        } else {
            let t0 = (&raw const (*a).seconds[1]).read_unaligned();
            if t0 == 0 {
                return 0;
            }
            let t1 = (&raw const (*b).seconds[1]).read_unaligned();
            if t1 == 0 {
                return 0;
            }
            difference(t0, t1)
        };
        out.write_unaligned(span);
    }
    1
}

unsafe extern "C" fn user_difference(a: *const u8, b: *const u8) -> i64 {
    let (a, b) = (a.cast::<Snapshot>(), b.cast::<Snapshot>());
    unsafe {
        let first = (&raw const (*a).contexts[0].point.source).read_unaligned();
        let second = (&raw const (*b).contexts[0].point.source).read_unaligned();
        if first != second
            || ((&raw const (*a).automatic).read() != 0 && (&raw const (*b).automatic).read() != 0)
        {
            return 0;
        }
        difference(
            (&raw const (*a).contexts[0].offset).read_unaligned(),
            (&raw const (*b).contexts[0].offset).read_unaligned(),
        )
    }
}

unsafe extern "C" fn claim(
    ctx: *mut c_void,
    snap: *const u8,
    max_penalty: *const i64,
    acceptable: *const i64,
    callback: Ref,
) -> u64 {
    type Claim = unsafe extern "C" fn(*mut c_void, *const u8, *const i64, *const i64, Ref) -> u64;
    static DETAIL: OnceLock<Claim> = OnceLock::new();
    // SAFETY: The SDK detail entry has the same five-argument ABI as the
    // public service. The host never interprets the opaque claim context.
    let implementation = DETAIL.get_or_init(|| unsafe {
        let ptr = guest_sym(c"_ZN2nn4time6detail39ClaimPeriodicBenefitWithUserSystemClockEPNS0_27PeriodicBenefitClaimContextERKNS0_13ClockSnapshotERKNS_8TimeSpanES9_PKNS0_25CheckCalendarTimeCallbackE".as_ptr());
        if ptr.is_null() {
            dm_log(c"[dm] FATAL time: the sdk has ClaimPeriodicBenefitWithUserSystemClock but not its detail:: implementation".as_ptr());
            std::process::abort();
        }
        std::mem::transmute::<*mut c_void, Claim>(ptr)
    });
    let result = unsafe { implementation(ctx, snap, max_penalty, acceptable, callback) };
    unsafe {
        dm_log(
            c"[dm] time: periodic benefit claim → %u".as_ptr(),
            result as u32,
        )
    };
    result
}

unsafe extern "C" fn no_update(point: *mut u8) -> u32 {
    // There is no known last correction. An all-zero source ID is deliberate.
    unsafe { point.write_bytes(0, size_of::<Point>()) };
    0
}
unsafe extern "C" fn location_updated(name: *mut u8, point: *mut u8) -> u32 {
    unsafe {
        get_location(name);
        no_update(point)
    }
}

#[unsafe(no_mangle)]
#[unsafe(link_section = "__DATA,swforce")]
static feo_time_services: [Entry; 40] = [
    service!(
        c"_ZN2nn4time21GetDeviceLocationNameEPNS0_12LocationNameE",
        c"device time zone name → host time zone (IANA name)",
        get_location(*mut u8) -> u32
    ),
    service!(
        c"_ZN2nn4time10InitializeEv",
        c"connect to the time service; clocks come from the host system time instead",
        initialize() -> u32
    ),
    service!(
        c"_ZN2nn4time13IsInitializedEv",
        c"the time service is taken over, always initialized",
        initialized() -> i32
    ),
    service!(
        c"_ZN2nn4time19StandardSteadyClock19GetCurrentTimePointEPNS0_20SteadyClockTimePointE",
        c"steady clock → launch-anchored host monotonic clock (seconds), fixed source ID",
        steady_point(*mut u8) -> u32
    ),
    service!(
        c"_ZN2nn4time38GetStandardSteadyClockCurrentTimePointEPNS0_20SteadyClockTimePointE",
        c"steady clock (the free function form, SDK 20) → host monotonic clock",
        steady_point(*mut u8) -> u32
    ),
    service!(
        c"_ZN2nn4time19StandardSteadyClock3nowEv",
        c"steady clock (std::chrono form) → host monotonic clock (seconds)",
        steady_now() -> i64
    ),
    service!(
        c"_ZN2nn4time23StandardUserSystemClock14GetCurrentTimeEPNS0_9PosixTimeE",
        c"user clock → host time()",
        current(*mut i64) -> u32
    ),
    service!(
        c"_ZN2nn4time25AdjustableUserSystemClock14GetCurrentTimeEPNS0_9PosixTimeE",
        c"adjustable user clock → host time(), as the user clock",
        current(*mut i64) -> u32
    ),
    service!(
        c"_ZN2nn4time26StandardNetworkSystemClock14GetCurrentTimeEPNS0_9PosixTimeE",
        c"network clock → host time(), as the user clock (the host's clock is network-set)",
        network(*mut i64) -> u32
    ),
    service!(
        c"_ZN2nn4time41GetStandardUserSystemClockCurrentTimespecEP8timespec",
        c"C library real-time clock from the user clock → host real time",
        real_timespec(*mut i64) -> i32
    ),
    service!(
        c"_ZN2nn4time43GetAdjustableUserSystemClockCurrentTimespecEP8timespec",
        c"C library real-time clock from the adjustable user clock → host real time",
        real_timespec(*mut i64) -> i32
    ),
    service!(
        c"_ZN2nn4time37GetStandardSteadyClockCurrentTimespecEP8timespec",
        c"C library monotonic clock from the steady clock → host monotonic time",
        mono_timespec(*mut i64) -> i32
    ),
    service!(
        c"_ZN2nn4time23StandardUserSystemClock21GetSystemClockContextEPNS0_18SystemClockContextE",
        c"user clock context from the time service; the host's user clock over its steady clock, renewed when the host clock is set",
        context(*mut u8) -> u32
    ),
    service!(
        c"_ZN2nn4time23StandardUserSystemClock3nowEv",
        c"user clock → host time()",
        wall_now() -> i64
    ),
    service!(
        c"_ZN2nn4time23StandardUserSystemClock9to_time_tERKNSt3__16chrono10time_pointINS0_17SystemClockTraitsENS3_8durationIlNS2_5ratioILl1ELl1EEEEEEE",
        c"the SDK implementation pairs with now(), taken over with it",
        to_time_t(*const i64) -> i64
    ),
    service!(
        c"_ZN2nn4time26StandardNetworkSystemClock3nowEv",
        c"network clock → host time(), as the user clock",
        wall_now() -> i64
    ),
    service!(
        c"_ZN2nn4time26StandardNetworkSystemClock21GetSystemClockContextEPNS0_18SystemClockContextE",
        c"network clock context, as the user clock's (the host's clock is network-set)",
        context(*mut u8) -> u32
    ),
    service!(
        c"_ZN2nn4time25AdjustableUserSystemClock6AdjustEv",
        c"adjustable user clock follows the host clock directly; no SDK copy to update",
        adjust()
    ),
    service!(
        c"_ZN2nn4time25AdjustableUserSystemClock3nowEv",
        c"adjustable user clock now() → host time(), as the user clock",
        wall_now() -> i64
    ),
    service!(
        c"_ZN2nn4time25AdjustableUserSystemClock21GetSystemClockContextEPNS0_18SystemClockContextE",
        c"adjustable user clock context, as the user clock's",
        context(*mut u8) -> u32
    ),
    service!(
        c"_ZN2nn4time28AdjustableNetworkSystemClock6AdjustEv",
        c"adjustable network clock follows the host clock directly; no SDK copy to update",
        adjust()
    ),
    service!(
        c"_ZN2nn4time28AdjustableNetworkSystemClock14GetCurrentTimeEPNS0_9PosixTimeE",
        c"adjustable network clock → host time(), as the network clock",
        network(*mut i64) -> u32
    ),
    service!(
        c"_ZN2nn4time28AdjustableNetworkSystemClock3nowEv",
        c"adjustable network clock now() → host time(), as the network clock",
        wall_now() -> i64
    ),
    service!(
        c"_ZN2nn4time28AdjustableNetworkSystemClock21GetSystemClockContextEPNS0_18SystemClockContextE",
        c"adjustable network clock context, as the network clock's",
        context(*mut u8) -> u32
    ),
    service!(
        c"_ZN2nn4time44GetStandardNetworkSystemClockCurrentTimespecEP8timespec",
        c"real time from the network clock → host real time, as the user clock",
        real_timespec(*mut i64) -> i32
    ),
    service!(
        c"_ZN2nn4time46GetAdjustableNetworkSystemClockCurrentTimespecEP8timespec",
        c"real time from the adjustable network clock → host real time, as the user clock",
        real_timespec(*mut i64) -> i32
    ),
    service!(
        c"_ZN2nn4time14ToCalendarTimeEPNS0_12CalendarTimeEPNS0_22CalendarAdditionalInfoERKNS0_9PosixTimeE",
        c"time zone rules of the time service; uses the host localtime_r instead",
        to_calendar(*mut Calendar, *mut Info, *const i64) -> u32
    ),
    service!(
        c"_ZN2nn4time16LoadTimeZoneRuleEPNS0_12TimeZoneRuleERKNS0_12LocationNameE",
        c"time zone rule from the time service; the host converts with its own zone, the rule stays unused",
        load_rule(*mut c_void, *const c_char) -> u32
    ),
    service!(
        c"_ZN2nn4time14ToCalendarTimeEPNS0_12CalendarTimeEPNS0_22CalendarAdditionalInfoERKNS0_9PosixTimeERKNS0_12TimeZoneRuleE",
        c"conversion with an explicit time zone rule; same as the device zone (host localtime_r)",
        to_calendar_rule(*mut Calendar, *mut Info, *const i64, Ref) -> u32
    ),
    service!(
        c"_ZN2nn4time26StandardNetworkSystemClock20IsAccuracySufficientEv",
        c"network clock accuracy (time service): the host does not know its last sync, never sufficient",
        accurate() -> u32
    ),
    service!(
        c"_ZN2nn4time13ClockSnapshot29CreateWithStandardSystemClockEPS1_",
        c"snapshot from the time service; the host fills it on the spot (network clock = user clock)",
        snapshot(*mut u8) -> u32
    ),
    service!(
        c"_ZN2nn4time13ClockSnapshot31CreateWithAdjustableSystemClockEPS1_",
        c"adjustable clock snapshot from host time; the host has no time service session",
        adjustable_snapshot(*mut u8) -> u32
    ),
    service!(
        c"_ZN2nn4time20CalculateSpanBetweenEPNS_8TimeSpanERKNS0_13ClockSnapshotES5_",
        c"span between two snapshots (time service): their steady time points, else their network times",
        span_between(*mut i64, *const u8, *const u8) -> u32
    ),
    service!(
        c"_ZN2nn4time48CalculateStandardUserSystemClockDifferenceByUserERKNS0_13ClockSnapshotES3_",
        c"user clock change between two snapshots (time service): from their user clock offsets",
        user_difference(*const u8, *const u8) -> i64
    ),
    service!(
        c"_ZN2nn4time39ClaimPeriodicBenefitWithUserSystemClockEPNS0_27PeriodicBenefitClaimContextERKNS0_13ClockSnapshotERKNS_8TimeSpanES8_PKNS0_25CheckCalendarTimeCallbackE",
        c"periodic benefit claim (time service session check); the SDK's detail implementation compares the snapshots",
        claim(*mut c_void, *const u8, *const i64, *const i64, Ref) -> u64
    ),
    service!(
        c"_ZN2nn4time6detail56GetStandardUserSystemClockAutomaticCorrectionUpdatedTimeEPNS0_20SteadyClockTimePointE",
        c"when automatic correction was last switched (time service); not known on the host: a time point of no clock",
        no_update(*mut u8) -> u32
    ),
    service!(
        c"_ZN2nn4time6detail35GetDeviceLocationNameAndUpdatedTimeEPNS0_12LocationNameEPNS0_20SteadyClockTimePointE",
        c"device location and when it was set (time service): the host's zone (IANA name), as in its snapshots, and a time point of no clock",
        location_updated(*mut u8, *mut u8) -> u32
    ),
    service!(
        c"_ZN2nn4time11ToPosixTimeEPiPNS0_9PosixTimeEiRKNS0_12CalendarTimeE",
        c"time zone rules of the time service; uses the host mktime instead",
        to_posix(*mut i32, *mut i64, i32, *const Calendar) -> u32
    ),
    service!(
        c"_ZN2nn4time11ToPosixTimeEPiPNS0_9PosixTimeEiRKNS0_12CalendarTimeERKNS0_12TimeZoneRuleE",
        c"conversion with an explicit time zone rule; same as the device zone (host mktime)",
        to_posix_rule(*mut i32, *mut i64, i32, *const Calendar, Ref) -> u32
    ),
    service!(
        c"_ZN2nn4time18ToPosixTimeFromUtcERKNS0_12CalendarTimeE",
        c"UTC calendar → absolute seconds; host timegm",
        to_utc(*const Calendar) -> i64
    ),
];
