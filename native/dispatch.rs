// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Host imports and the AArch64 gate dispatcher. The loader resolves names and
//! registers every module's gates before any guest thread enters entry.S.
use std::{
    cell::UnsafeCell,
    collections::HashMap,
    ffi::{CStr, CString, c_char, c_void},
    sync::{
        LazyLock, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
};

type Text = *const c_char;
type Ptr = *mut c_void;
type Observer = unsafe extern "C" fn(*mut u64, i32);
const STUB_COUNT: usize = 4096; // entry.S, two instructions per named stub
const OBS_MAX: usize = 31; // dm.h

#[repr(C)]
struct Entry {
    name: Text,
    function: Ptr,
}
const _: () = assert!(size_of::<Entry>() == 16 && align_of::<Entry>() == 8);

#[repr(C)]
#[derive(Default)]
struct DlInfo {
    file: Text,
    base: Ptr,
    symbol: Text,
    address: Ptr,
}

unsafe extern "C" {
    static __dso_handle: u8;
    static unimpl_stubs: [u64; STUB_COUNT];
    static mut g_flag: [i32; 6]; // dm_flags: thr, svc, fs, dbg, imports, bootprof
    static mut g_key18: usize;
    fn getsectiondata(image: *const u8, segment: Text, section: Text, len: *mut usize)
    -> *const u8;
    fn dladdr(function: Ptr, info: *mut DlInfo) -> i32;
    fn dm_log(format: Text, ...);
    fn hlecount_wrap(kind: Text, name: Text, function: Ptr) -> Ptr;
    fn pthread_setspecific(key: usize, value: *const c_void) -> i32;
    fn guest_clock_read_wait();
    fn dm_clock_poll(site: u64, regs: *const u64);
    fn guest_ticks() -> u64;
    fn guest_applet_wait();
    fn thr_svc_enter(regs: *mut u64, orig: u64);
    fn thr_svc_leave();
    fn dm_spin_wait(ret: u64, orig: u64);
    fn svc_dispatch(number: i32, regs: *mut u64, orig: u64) -> u64;
}

macro_rules! fatal {
    ($format:expr $(, $value:expr)*) => {{
        unsafe { dm_log($format.as_ptr() $(, $value)*) };
        std::process::abort()
    }};
}

// Only the host's fixed set of registrations populates this table. Use
// Apple's hardware CRC instructions for word-at-a-time name lookup here.
// Guest-provided stub names retain the standard randomized map below.
#[cfg(target_feature = "crc")]
#[derive(Default)]
struct ImportHash(u32);

#[cfg(target_feature = "crc")]
impl std::hash::Hasher for ImportHash {
    fn finish(&self) -> u64 {
        // HashMap uses bits from both ends of the hash.
        let h = u64::from(self.0);
        (h << 32) | h
    }

    fn write(&mut self, bytes: &[u8]) {
        use core::arch::aarch64::{__crc32cb, __crc32cd};
        let (words, tail) = bytes.as_chunks::<8>();
        let mut h = self.0;
        // SAFETY: This implementation is compiled only for CPUs with CRC.
        unsafe {
            for &word in words {
                h = __crc32cd(h, u64::from_ne_bytes(word));
            }
            for &byte in tail {
                h = __crc32cb(h, byte);
            }
        }
        self.0 = h;
    }
}

#[cfg(target_feature = "crc")]
type Imports = HashMap<&'static [u8], usize, std::hash::BuildHasherDefault<ImportHash>>;
#[cfg(not(target_feature = "crc"))]
type Imports = HashMap<&'static [u8], usize>;

// Use the image containing the host, including when it is linked into a
// library. All registration strings and functions live for that image.
static IMPLEMENTATIONS: LazyLock<Imports> = LazyLock::new(|| {
    let mut bytes = 0;
    let data = unsafe {
        getsectiondata(
            &raw const __dso_handle,
            c"__DATA".as_ptr(),
            c"swhle".as_ptr(),
            &mut bytes,
        )
    };
    if data.is_null() {
        return Imports::default();
    }
    // SAFETY: registration.h guarantees a dense, naturally aligned section
    // of hle_ent records. Ignore any bytes after the last complete entry.
    let count = bytes / size_of::<Entry>();
    let entries = unsafe { std::slice::from_raw_parts(data.cast::<Entry>(), count) };
    let mut index = Imports::with_capacity_and_hasher(count, Default::default());
    for entry in entries {
        let name = unsafe { CStr::from_ptr(entry.name) };
        // Link order decides ties, including registrations from C and Rust.
        index
            .entry(name.to_bytes())
            .or_insert(entry.function as usize);
    }
    index
});

pub(crate) fn implementation(key: &[u8]) -> Option<Ptr> {
    let index = &*IMPLEMENTATIONS;
    let function = index.get(key).or_else(|| match key {
        // The OpenGL SDK also imports _glFoo. An explicit _glFoo wins.
        [b'_', b'g', b'l', b'A'..=b'Z', ..] => index.get(&key[1..]),
        _ => None,
    })?;
    Some(*function as Ptr)
}

// Keep each missing name independent of the lifetime of the module which
// first requested it. Only import resolution writes the index. A guest call
// through a stub reads its own slot without taking the loader's locks.
static MISSING: LazyLock<Mutex<HashMap<&'static CStr, usize>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static NAMES: [OnceLock<CString>; STUB_COUNT] = [const { OnceLock::new() }; STUB_COUNT];
static REPORTED: [AtomicBool; STUB_COUNT] = [const { AtomicBool::new(false) }; STUB_COUNT];

fn stub(name: &CStr) -> Ptr {
    let mut index = MISSING.lock().unwrap_or_else(|e| e.into_inner());
    let slot = match index.get(name) {
        Some(&slot) => slot,
        None => {
            let slot = index.len();
            if slot == STUB_COUNT {
                fatal!(c"[dm] FATAL stub overflow");
            }
            let saved = NAMES[slot].get_or_init(|| name.to_owned());
            index.insert(saved, slot);
            slot
        }
    };
    (&raw const unimpl_stubs)
        .cast::<u64>()
        .wrapping_add(slot)
        .cast_mut()
        .cast()
}

/// # Safety
/// `regs` must reference the saved register frame from `unimpl_entry`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn unimpl_c(idx: u32, regs: *mut u64) -> u64 {
    let i = idx as usize;
    if i >= STUB_COUNT {
        fatal!(c"[dm] FATAL invalid stub index %u", idx);
    }
    // Only the first call has to write the shared cache line.
    if !REPORTED[i].load(Relaxed) && !REPORTED[i].swap(true, Relaxed) {
        let Some(name) = NAMES[i].get() else {
            fatal!(c"[dm] FATAL invalid stub index %u", idx);
        };
        // SAFETY: unimpl_entry saves x0 through x8 in its stack frame.
        unsafe {
            dm_log(
                c"[dm] UNIMPL %s (x0=%#llx x1=%#llx x2=%#llx)".as_ptr(),
                name.as_ptr(),
                *regs,
                *regs.add(1),
                *regs.add(2),
            );
        }
    }
    0
}

/// # Safety
/// Pass a NUL-terminated import name under the loader's resolution lock
/// or before guest startup. Counting wrappers may retain the name.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn resolve_import(_module: Ptr, name: Text) -> u64 {
    let key = unsafe { CStr::from_ptr(name) };
    let (kind, function) = if let Some(function) = implementation(key.to_bytes()) {
        if unsafe { g_flag[4] != 0 } {
            let mut info = DlInfo::default();
            unsafe {
                dladdr(function, &mut info);
                dm_log(c"[dm] import %s -> %s".as_ptr(), name, info.symbol);
            }
        }
        (c"HLE", function)
    } else {
        (c"STUB", stub(key))
    };
    unsafe { hlecount_wrap(kind.as_ptr(), name, function) as u64 }
}

/// # Safety
/// `name` must be a readable NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hle_implements(name: Text) -> i32 {
    implementation(unsafe { CStr::from_ptr(name) }.to_bytes()).is_some() as i32
}

#[unsafe(no_mangle)]
pub extern "C" fn stubs_report() {
    let count = MISSING.lock().unwrap_or_else(|e| e.into_inner()).len();
    unsafe { dm_log(c"[dm] stubs=%u".as_ptr(), count as u32) };
}

#[derive(Clone, Copy)]
enum Kind {
    Svc,
    Clock,
    Observe,
    Spin,
}

#[derive(Clone, Copy)]
struct Gate {
    ret: u64,
    orig: u64,
    arg: i32,
    kind: Kind,
}

impl Gate {
    const EMPTY: Self = Self {
        ret: 0,
        orig: 0,
        arg: 0,
        kind: Kind::Svc,
    };
}

// Keep all lookup metadata together before the colder observation callbacks.
#[repr(C)]
struct Table {
    slots: Vec<Gate>,
    count: usize,
    shift: u32,
    present: u32,
    observers: [Option<Observer>; OBS_MAX],
}

impl Table {
    const fn new() -> Self {
        Self {
            slots: Vec::new(),
            count: 0,
            shift: 0,
            present: 0,
            observers: [None; OBS_MAX],
        }
    }

    // All modules share this table. Keys are absolute return addresses. The
    // upper bits of the scaled product disperse equally spaced instructions.
    #[inline]
    fn slot(&self, ret: u64) -> (usize, &Gate) {
        let hash = (ret >> 2).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let mask = self.slots.len() - 1;
        let mut i = (hash >> self.shift) as usize & mask;
        loop {
            let gate = &self.slots[i];
            if gate.ret == ret || gate.ret == 0 {
                return (i, gate);
            }
            i = (i + 1) & mask;
        }
    }

    #[cold]
    fn grow(&mut self) {
        let n = self.slots.len();
        if n > usize::MAX / 2 / size_of::<Gate>() {
            fatal!(c"[dm] FATAL gate table too large");
        }
        let cap = if n == 0 { 1 << 15 } else { n * 2 };
        let mut slots = Vec::new();
        if slots.try_reserve_exact(cap).is_err() {
            fatal!(c"[dm] FATAL gate table allocation for %zu entries", cap);
        }
        slots.resize(cap, Gate::EMPTY);
        self.shift = 64 - cap.trailing_zeros();
        for gate in std::mem::replace(&mut self.slots, slots) {
            if gate.ret != 0 {
                let (i, _) = self.slot(gate.ret);
                self.slots[i] = gate;
            }
        }
    }
}

// SAFETY: The single loader owns registration and callback installation. It
// joins before guest execution. Only shared reads occur until the lifecycle
// code parks all guest threads before dm_modules_teardown. No lock, allocation
// or module lookup is required when a guest thread crosses a gate.
struct Gates(UnsafeCell<Table>);
unsafe impl Sync for Gates {}
static GATES: Gates = Gates(UnsafeCell::new(Table::new()));

fn observation(id: i32) -> usize {
    if !(1..OBS_MAX as i32).contains(&id) {
        fatal!(c"[dm] FATAL observation gate number out of range %d", id);
    }
    id as usize
}

/// # Safety
/// Only the loader may change callbacks before guest execution. Installed
/// functions must remain valid through guest shutdown.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gate_obs_set(id: i32, callback: Option<Observer>) {
    unsafe { (*GATES.0.get()).observers[observation(id)] = callback };
}

/// # Safety
/// Do not race module registration or teardown.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gate_obs_present(id: i32) -> i32 {
    ((1..OBS_MAX as i32).contains(&id) && unsafe { (*GATES.0.get()).present & (1 << id) != 0 })
        as i32
}

/// # Safety
/// The loader must have exclusive access to the gate table, and `name`
/// must be a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gate_register(ret: u64, name: Text, arg: i32, orig: u64) {
    let table = unsafe { &mut *GATES.0.get() };
    let kind = match unsafe { CStr::from_ptr(name) }.to_bytes() {
        b"svc" => Kind::Svc,
        b"cntpct" | b"cntvct" => {
            if !(0..=31).contains(&arg) {
                fatal!(c"[dm] FATAL invalid clock register %d", arg);
            }
            Kind::Clock
        }
        b"obs" => {
            table.present |= 1 << observation(arg & 0xff);
            Kind::Observe
        }
        b"spin" => Kind::Spin,
        _ => fatal!(c"[dm] FATAL unknown gate kind %s", name),
    };
    if ret == 0 {
        fatal!(c"[dm] FATAL invalid gate address %#llx", ret);
    }
    if table.count == table.slots.len() / 4 {
        table.grow();
    }
    let (i, gate) = table.slot(ret);
    if gate.ret != 0 {
        fatal!(c"[dm] FATAL gate registered twice %#llx", ret);
    }
    table.slots[i] = Gate {
        ret,
        orig,
        arg,
        kind,
    };
    table.count += 1;
}

/// # Safety
/// All guest threads must be parked and the loader quiescent.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dm_gates_teardown() {
    unsafe { *GATES.0.get() = Table::new() };
}

/// # Safety
/// Pass the current thread's 800-byte saved gate frame from `entry.S` only
/// while the guest is running and the registered gates are immutable. The
/// frame's saved SP must point to the guest's writable x29/x30 pair.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gate_dispatch(ret: u64, regs: *mut u64) -> u64 {
    let table = unsafe { &*GATES.0.get() };
    if table.slots.is_empty() {
        fatal!(c"[dm] FATAL unknown gate at %#llx", ret);
    }
    let (_, &gate) = table.slot(ret);
    if gate.ret == 0 {
        fatal!(c"[dm] FATAL unknown gate at %#llx", ret);
    }
    // SAFETY: Registration validated clock destinations and observation IDs.
    // The loader published all callbacks and platform TLS keys before entry.
    unsafe {
        match gate.kind {
            Kind::Clock => {
                guest_clock_read_wait();
                dm_clock_poll(gate.orig, regs);
                let ticks = guest_ticks();
                match gate.arg {
                    // x18 belongs to Darwin. Guest reads use its TLS slot.
                    18 => {
                        pthread_setspecific(g_key18, ticks as *const c_void);
                    }
                    // The rewriter's site_gate pops these from the guest SP
                    // saved at offset 792. regs[30] is the gate continuation.
                    29 | 30 => {
                        let pair = regs.add(792 / 8).read() as *mut u64;
                        pair.add((gate.arg - 29) as usize).write(ticks);
                    }
                    31 => {} // XZR discards the value, but still polls.
                    _ => regs.add(gate.arg as usize).write(ticks),
                }
                ticks
            }
            Kind::Observe => {
                if let Some(callback) = table.observers[(gate.arg & 0xff) as usize] {
                    callback(regs, gate.arg >> 8);
                }
                0
            }
            Kind::Spin | Kind::Svc => {
                // A sleeping spin gate needs the same pause context as an SVC.
                thr_svc_enter(regs, gate.orig);
                let result = if matches!(gate.kind, Kind::Spin) {
                    dm_spin_wait(ret, gate.orig);
                    0
                } else {
                    svc_dispatch(gate.arg, regs, gate.orig)
                };
                guest_applet_wait();
                thr_svc_leave();
                result
            }
        }
    }
}
