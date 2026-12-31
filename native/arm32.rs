// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! AArch32 guest memory, thread context, Horizon system calls and AAPCS-VFP
//! to Darwin AArch64 import bridges. See nxnative host/arm32.h and arm32_entry.S.
//! The loader initializes mappings and module descriptors before starting
//! threads and joins all users before teardown. Keep context accesses raw
//! across callbacks, which may re-enter the same guest on the same thread.
use std::{
    cell::{Cell, UnsafeCell},
    collections::HashMap,
    ffi::{CStr, CString, c_char, c_void},
    mem::{offset_of, transmute},
    ptr::{self, null_mut},
    sync::{
        Arc, LazyLock, Mutex, MutexGuard,
        atomic::{
            AtomicBool, AtomicPtr, AtomicU32,
            Ordering::{Acquire, Relaxed, Release},
        },
    },
};

type Ptr = *mut c_void;
type Text = *const c_char;
const WINDOW: usize = 0x1_0001_0000; // Includes the 64 KiB guard above 4 GiB
const MOD_START: u32 = 0x0040_0000;
const HLE_BASE: u32 = 0x0800_0000;
const RETURN: u32 = 0x08ff_fffc;
const TLS: u32 = 0x0900_0000;
const AUX: u32 = 0x0a00_0000;
const STACK: u32 = 0x1000_0000;
const PAGE: u32 = 4096;
const PAGES: usize = ((AUX - TLS) / PAGE) as usize;

#[repr(C)]
#[derive(Clone, Copy)]
struct Module {
    base: u32,
    text: u32,
    translated: *mut u8,
    offsets: *const u32,
    name: Text,
    image: u32,
    thumb_count: u32,
}

#[repr(C)]
struct Context {
    r: [u32; 16],
    flags: [u32; 4], // NZCV, Q/GE, FPSCR NZCV, FPSCR
    tls: u32,
    tpidrurw: u32,
    pad: [u32; 2],
    v: [u32; 64],
    svc: Ptr,
    fallback: Ptr,
    counter: Ptr,
    hle: Ptr,
    directory: Ptr,
    base: *mut u8,
    host_sp: u64,
    call_lr: u64,
}

const _: () = {
    assert!(size_of::<Module>() == 40 && offset_of!(Module, offsets) == 16);
    assert!(size_of::<Context>() == 0x1a0 && align_of::<Context>() == 8);
    assert!(offset_of!(Context, flags) == 0x40 && offset_of!(Context, tls) == 0x50);
    assert!(offset_of!(Context, tpidrurw) == 0x54 && offset_of!(Context, v) == 0x60);
    assert!(offset_of!(Context, svc) == 0x160 && offset_of!(Context, hle) == 0x178);
    assert!(offset_of!(Context, directory) == 0x180 && offset_of!(Context, base) == 0x188);
    assert!(offset_of!(Context, host_sp) == 0x190 && offset_of!(Context, call_lr) == 0x198);
};

#[unsafe(no_mangle)]
static mut g_is_arm32: i32 = 0;
#[unsafe(no_mangle)]
static mut g_guest32_base: *mut u8 = null_mut();
#[unsafe(no_mangle)]
static mut g_arm32_mod_dir: [*mut Module; 65536] = [null_mut(); 65536];

unsafe extern "C" {
    static mut g_keytlr: usize;
    static __dso_handle: u8;
    fn getsectiondata(image: *const u8, segment: Text, section: Text, len: *mut usize)
    -> *const u8;
    fn dm_log(format: Text, ...);
    fn dm_thread_native_wait(entering: i32);
    fn arm32_pop_notification() -> u32;
    fn guest_clock_wait();
    fn guest_ticks() -> u64;
    fn guest_applet_wait();
    fn svc_dispatch(number: i32, regs: *mut u64, orig: u64) -> u64;
    fn sf_send_sync_request(handle: u32, msg: *mut u32, size: u64) -> u32;
    fn feo_sdk_worker_reset();
    fn arm32_enter(ctx: *mut Context, entry: u32);
    fn arm32_svc_trampoline();
    fn arm32_fallback_trampoline();
    fn arm32_cntpct_trampoline();
    fn arm32_hle_trampoline();

    fn pthread_key_create(out: *mut usize, destructor: Option<unsafe extern "C" fn(Ptr)>) -> i32;
    fn pthread_key_delete(key: usize) -> i32;
    fn pthread_getspecific(key: usize) -> Ptr;
    fn pthread_setspecific(key: usize, value: *const c_void) -> i32;
    fn mmap(base: Ptr, len: usize, prot: i32, flags: i32, fd: i32, offset: i64) -> Ptr;
    fn munmap(base: Ptr, len: usize) -> i32;
    fn mprotect(base: Ptr, len: usize, prot: i32) -> i32;
    fn __error() -> *mut i32;
}

macro_rules! fatal {
    ($format:expr $(, $value:expr)*) => {{
        unsafe { dm_log($format.as_ptr() $(, $value)*) };
        std::process::abort()
    }};
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

// Offsets are valid only in the current window. Host imports are given
// null for guest address zero. Mapping and byte extents are the calling
// guest's responsibility, as for native pointers passed by AArch64 code.
fn guest(addr: u32) -> *mut u8 {
    let base = unsafe { g_guest32_base };
    if addr == 0 || base.is_null() {
        null_mut()
    } else {
        base.wrapping_add(addr as usize)
    }
}

fn address(p: u64) -> u32 {
    let off = p.wrapping_sub(unsafe { g_guest32_base } as u64);
    u32::try_from(off).unwrap_or(p as u32)
}

#[repr(align(16))]
struct Local(UnsafeCell<Context>);
thread_local! {
    // Context consists of integers and nullable raw pointers only.
    static CTX: Local = const { Local(UnsafeCell::new(unsafe { std::mem::zeroed() })) };
    static READY: Cell<bool> = const { Cell::new(false) };
}

struct Pages {
    free: [u16; PAGES],
    count: usize,
    used: usize,
}
static TLS_PAGES: Mutex<Pages> = Mutex::new(Pages {
    free: [0; PAGES],
    count: 0,
    used: 0,
});
static mut TLS_KEY: usize = 0;
static AUX_NEXT: AtomicU32 = AtomicU32::new(AUX);
static HELPER_ID: AtomicU32 = AtomicU32::new(0x1f000);
static STRINGS: Mutex<Vec<(CString, u32)>> = Mutex::new(Vec::new());

// A pthread destructor also runs on cancellation and pthread_exit. Store
// just the guest offset so the host thread never owns a pointer to free.
unsafe extern "C" fn release_page(p: Ptr) {
    let mut pages = lock(&TLS_PAGES);
    let i = pages.count;
    pages.free[i] = ((p as u32 - TLS) / PAGE) as u16;
    pages.count += 1;
}

fn take_page() -> u32 {
    let key = unsafe { TLS_KEY };
    let old = unsafe { pthread_getspecific(key) } as u32;
    if old != 0 {
        return old;
    }
    let index = {
        let mut pages = lock(&TLS_PAGES);
        if pages.count > 0 {
            pages.count -= 1;
            pages.free[pages.count] as usize
        } else {
            if pages.used == PAGES {
                fatal!(
                    c"[dm] FATAL arm32: TLS pool exhausted (%d threads alive)",
                    PAGES as i32
                );
            }
            pages.used += 1;
            pages.used - 1
        }
    };
    let page = TLS + index as u32 * PAGE;
    if unsafe { pthread_setspecific(key, page as Ptr) } != 0 {
        fatal!(c"[dm] FATAL arm32: cannot install the key for TLS pages");
    }
    page
}

fn commit(addr: u32, size: u32, what: &CStr) {
    if unsafe { mprotect(guest(addr).cast(), size as usize, 3) } != 0 {
        fatal!(
            c"[dm] FATAL arm32: mprotect %s failed (errno %d)",
            what.as_ptr(),
            *__error()
        );
    }
}

#[unsafe(no_mangle)]
extern "C" fn arm32_runtime_init() {
    let base = unsafe {
        if !g_guest32_base.is_null() {
            return;
        }
        // Darwin MAP_ANON | MAP_PRIVATE, initially PROT_NONE.
        mmap(null_mut(), WINDOW, 0, 0x1002, -1, 0)
    };
    if base as isize == -1 {
        fatal!(
            c"[dm] FATAL arm32: cannot reserve 4 GiB guest address space (errno %d)",
            *__error()
        );
    }
    unsafe { g_guest32_base = base.cast() };
    commit(TLS, AUX - TLS, c"TLS pool");
    if unsafe { pthread_key_create(&raw mut TLS_KEY, Some(release_page)) } != 0 {
        fatal!(c"[dm] FATAL arm32: cannot create the key for TLS pages");
    }
    commit(AUX, STACK - AUX, c"aux pool");
    commit(STACK, 4 << 20, c"main stack");
    unsafe {
        dm_log(
            c"[dm] arm32: reserved 4 GiB guest window at %p".as_ptr(),
            base,
        )
    };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arm32_register_module(desc: *mut Module) {
    let Some(d) = (unsafe { desc.as_ref() }) else {
        return;
    };
    if d.text != 0 {
        let first = d.base >> 16;
        let last = d.base.saturating_add(d.text - 1) >> 16;
        for i in first..=last {
            unsafe { g_arm32_mod_dir[i as usize] = desc };
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn arm32_alloc_aux(size: usize, align: usize) -> u32 {
    let mask = align.max(4) - 1;
    let mut cur = AUX_NEXT.load(Relaxed);
    loop {
        let Some(at) = (cur as usize)
            .checked_add(mask)
            .map(|a| a & !mask)
            .filter(|&a| a <= STACK as usize && size <= STACK as usize - a)
        else {
            fatal!(
                c"[dm] FATAL arm32: aux pool exhausted (%#zx more bytes, %#x used)",
                size,
                cur - AUX
            );
        };
        // Only reserves bytes. Callers publish initialized data separately.
        match AUX_NEXT.compare_exchange_weak(cur, (at + size) as u32, Relaxed, Relaxed) {
            Ok(_) => return at as u32,
            Err(next) => cur = next,
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arm32_dup_str(raw: Text) -> u32 {
    if raw.is_null() {
        return 0;
    }
    let s = unsafe { CStr::from_ptr(raw) };
    let mut cache = lock(&STRINGS);
    if let Some((_, at)) = cache.iter().find(|(name, _)| name.as_c_str() == s) {
        return *at;
    }
    let bytes = s.to_bytes_with_nul();
    let at = arm32_alloc_aux(bytes.len(), 4);
    unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), guest(at), bytes.len()) };
    if cache.len() < 128 {
        cache.push((s.to_owned(), at));
    }
    at
}

fn context() -> *mut Context {
    CTX.with(|c| c.0.get())
}
#[unsafe(no_mangle)]
extern "C" fn arm32_thread_ctx() -> *mut u32 {
    context().cast()
}

#[unsafe(no_mangle)]
extern "C" fn arm32_thread_init(stack: u32) {
    let tls = take_page();
    let page = guest(tls);
    // Inline ThreadType at +0x200 and its handle at +0xf0 are needed by
    // native helpers which do not run the guest SDK thread initializer.
    unsafe {
        page.write_bytes(0, PAGE as usize);
        page.add(0x1f8).cast::<[u32; 2]>().write([tls + 0x200; 2]);
        let host = pthread_getspecific(g_keytlr).cast::<u8>();
        let id = if host.is_null() {
            0
        } else {
            host.add(0x110).cast::<u32>().read()
        };
        let id = if id != 0 {
            id
        } else {
            HELPER_ID.fetch_add(1, Relaxed)
        };
        page.add(0x110).cast::<u32>().write(id);
        page.add(0x2f0).cast::<u32>().write(id);
    }
    if unsafe { pthread_setspecific(g_keytlr, page.cast()) } != 0 {
        fatal!(c"[dm] FATAL arm32: cannot install thread-local region");
    }
    unsafe {
        let ctx = context();
        ctx.write_bytes(0, 1);
        (*ctx).r[13] = stack;
        (*ctx).tls = tls;
        (*ctx).svc = arm32_svc_trampoline as Ptr;
        (*ctx).fallback = arm32_fallback_trampoline as Ptr;
        (*ctx).counter = arm32_cntpct_trampoline as Ptr;
        (*ctx).hle = arm32_hle_trampoline as Ptr;
        (*ctx).directory = (&raw mut g_arm32_mod_dir).cast();
        (*ctx).base = g_guest32_base;
    }
    READY.set(true);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arm32_call_ctx(ctx: *mut Context, entry: u32) -> u32 {
    unsafe {
        let saved = (*ctx).r[14];
        (*ctx).r[14] = RETURN;
        arm32_enter(ctx, entry);
        (*ctx).r[14] = saved;
        (*ctx).r[0]
    }
}

#[unsafe(no_mangle)]
extern "C" fn arm32_call6(entry: u32, a: u32, b: u32, c: u32, d: u32, e: u32, f: u32) -> u32 {
    if !READY.get() {
        fatal!(c"[dm] FATAL arm32_call before arm32_thread_init");
    }
    let ctx = context();
    unsafe {
        let saved = ((*ctx).r, (*ctx).flags, (*ctx).v);
        let sp = saved.0[13].wrapping_sub(16) & !7;
        guest(sp).cast::<[u32; 2]>().write([e, f]);
        (&mut (*ctx).r)[..4].copy_from_slice(&[a, b, c, d]);
        (*ctx).r[13] = sp;
        (*ctx).r[14] = RETURN;
        arm32_enter(ctx, entry);
        let result = (*ctx).r[0];
        ((*ctx).r, (*ctx).flags, (*ctx).v) = saved;
        result
    }
}

#[unsafe(no_mangle)]
extern "C" fn arm32_call(entry: u32, a: u32, b: u32, c: u32, d: u32) -> u32 {
    arm32_call6(entry, a, b, c, d, 0, 0)
}

#[unsafe(no_mangle)]
extern "C" fn arm32_read_cntpct() -> u64 {
    unsafe {
        guest_clock_wait();
        guest_ticks()
    }
}

fn module(pc: u32) -> Option<Module> {
    // The loader pins each descriptor until all dispatching threads stop.
    unsafe { g_arm32_mod_dir[(pc >> 16) as usize].as_ref().copied() }
}

fn location(pc: u32) -> (Text, u32) {
    if let Some(m) = module(pc)
        && pc >= m.base
        && pc < m.base.wrapping_add(m.image)
    {
        (m.name, pc - m.base)
    } else {
        (c"?".as_ptr(), pc)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arm32_resolve_slow(ctx: *mut Context) -> Ptr {
    let r = unsafe { (*ctx).r };
    let pc = r[15];
    if pc & 1 != 0
        && let Some(m) = module(pc)
    {
        let key = pc.wrapping_sub(m.base);
        if key < m.text && m.thumb_count != 0 {
            // Sorted Thumb pairs follow the dense ARM offset table.
            let pairs = unsafe {
                std::slice::from_raw_parts(
                    m.offsets.add((m.text / 4) as usize).cast::<[u32; 2]>(),
                    m.thumb_count as usize,
                )
            };
            if let Ok(i) = pairs.binary_search_by_key(&key, |p| p[0]) {
                return m.translated.wrapping_add(pairs[i][1] as usize).cast();
            }
        }
    }
    let (name, off) = location(pc);
    let (lr, lo) = location(r[14]);
    fatal!(
        c"[dm] FATAL arm32: bad branch target %#x (%s+%#x) lr=%#x (%s+%#x) sp=%#x r0=%#x r1=%#x r2=%#x r3=%#x",
        pc, name, off, r[14], lr, lo, r[13], r[0], r[1], r[2], r[3]
    )
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arm32_fallback_insn(pc: u32, word: u32, ctx: *mut Context) -> u32 {
    let r = unsafe { (*ctx).r };
    let (name, off) = location(pc);
    let (lr, lo) = location(r[14]);
    if matches!(word, 0xe7ff_defe | 0xe7f0_00f0) {
        fatal!(
            c"[dm] FATAL arm32: guest TRAP (%#010x) at %s+%#x (pc=%#x lr=%s+%#x sp=%#x r0=%#x r1=%#x)",
            word, name, off, pc, lr, lo, r[13], r[0], r[1]
        )
    }
    fatal!(
        c"[dm] FATAL [RED] arm32: unimplemented ARM32 instruction %#010x at %s+%#x (pc=%#x lr=%s+%#x r0=%#x r1=%#x)",
        word, name, off, pc, lr, lo, r[0], r[1]
    )
}

// Horizon's 32-bit SVC register convention is independent of AAPCS.
// Never pass guest offsets directly where the host expects a pointer.
fn pair(lo: u32, hi: u32) -> u64 {
    u64::from(lo) | (u64::from(hi) << 32)
}

unsafe fn log_break(g: [u32; 16]) {
    unsafe extern "C" {
        fn snprintf(out: *mut c_char, len: usize, format: Text, ...) -> i32;
    }
    let val = if g[1] != 0 && g[2] == 4 {
        unsafe { guest(g[1]).cast::<u32>().read_unaligned() }
    } else {
        0
    };
    let (pc, po) = location(g[15]);
    let (lr, lo) = location(g[14]);
    let sp = g[13];
    unsafe {
        dm_log(
            c"[dm] arm32 Break at %s+%#x lr=%s+%#x r0=%#x r1=%#x(*=%#x) r2=%#x fp=%#x sp=%#x"
                .as_ptr(),
            pc,
            po,
            lr,
            lo,
            g[0],
            g[1],
            val,
            g[2],
            g[11],
            sp,
        )
    };
    // Stop at the next 64 KiB boundary, before a possible stack guard.
    let mut buf = [0 as c_char; 512];
    let mut pos = 0;
    let len = (0x10000 - (sp & 0xffff)).min(0x400);
    for i in 0..len / 4 {
        let a = sp + i * 4;
        if !(MOD_START..0xfe00_0000).contains(&a) || pos >= 440 {
            break;
        }
        unsafe {
            let (name, off) = location(guest(a).cast::<u32>().read_unaligned());
            if !name.is_null() && *name != b'?' as c_char {
                pos += snprintf(
                    buf.as_mut_ptr().add(pos),
                    buf.len() - pos,
                    c" [+0x%x]%s+%#x".as_ptr(),
                    i * 4,
                    name,
                    off,
                )
                .max(0) as usize;
            }
        }
    }
    if pos != 0 {
        unsafe { dm_log(c"[dm] arm32 stack:%s".as_ptr(), buf.as_ptr()) };
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arm32_svc_dispatch(num: u32, ctx: *mut Context) {
    let g = unsafe { (*ctx).r };
    if matches!(num, 0x21 | 0x22) {
        // SendSyncRequest, either in the TLR or in a supplied message buffer.
        unsafe {
            let (handle, buffer, len) = if num == 0x21 {
                (g[0], (*ctx).tls, 0x100)
            } else {
                (g[2], g[0], g[1])
            };
            (*ctx).r[0] = sf_send_sync_request(handle, guest(buffer).cast(), len as u64);
            guest_applet_wait();
        }
        return;
    }
    let p = |i: usize| guest(g[i]) as u64;
    let s = |i: usize| g[i] as i32 as u64;
    let [a, b, c, d] = [g[0], g[1], g[2], g[3]].map(u64::from);
    let mut r = [0u64; 32];
    match num {
        0x01 | 0x0c | 0x25 => r[1] = b,
        0x02 => r[..3].copy_from_slice(&[p(0), b, c]),
        0x03 => r[..4].copy_from_slice(&[p(0), b, c, d]),
        0x04 | 0x05 => r[..3].copy_from_slice(&[p(0), p(1), c]),
        0x06 => r[..3].copy_from_slice(&[p(0), 0, p(2)]),
        0x07 | 0x10 | 0x1e | 0x45 => {}
        0x08 => r[1..6].copy_from_slice(&[p(1), c, p(3), s(0), s(4)]),
        0x09 | 0x0a | 0x11 | 0x12 | 0x16 | 0x17 | 0x19 => r[0] = a,
        0x0b => r[0] = pair(g[0], g[1]),
        0x0d => r[..2].copy_from_slice(&[a, b]),
        0x0e => r[2] = c,
        0x0f => r[..3].copy_from_slice(&[a, s(1), pair(g[2], g[3])]),
        0x13 | 0x14 => r[..4].copy_from_slice(&[a, p(1), c, d]),
        0x15 => r[1..4].copy_from_slice(&[p(1), c, d]),
        0x18 => r[1..4].copy_from_slice(&[p(1), c, pair(g[0], g[3])]),
        0x1a | 0x26 => {
            if num == 0x26 {
                unsafe { log_break(g) };
            }
            r[..3].copy_from_slice(&[a, p(1), c]);
        }
        0x1b => r[0] = p(0),
        0x1c => r[..4].copy_from_slice(&[p(0), p(1), c, pair(g[3], g[4])]),
        0x1d => r[..2].copy_from_slice(&[p(0), s(1)]),
        0x1f => r[1] = p(1),
        0x27 | 0x2c | 0x2d => r[..2].copy_from_slice(&[p(0), b]),
        0x29 => r[1..4].copy_from_slice(&[b, c, pair(g[0], g[3])]),
        0x34 => r[..4].copy_from_slice(&[p(0), b, c, pair(g[3], g[4])]),
        0x35 => r[..4].copy_from_slice(&[p(0), b, c, s(3)]),
        _ => r[..4].copy_from_slice(&[a, b, c, d]),
    }
    // ARM32 has no AArch64 gate address. Supply an explicit absent site.
    unsafe { svc_dispatch(num as i32, r.as_mut_ptr(), 0) };
    if num == 0x06 && r[0] == 0 && g[0] != 0 {
        // MemoryInfo starts with a 64-bit base, possibly the end sentinel.
        unsafe {
            let mi = guest(g[0]).cast::<u64>();
            if let Some(offset) = mi.read_unaligned().checked_sub(g_guest32_base as u64) {
                mi.write_unaligned(offset.min(1 << 32));
            }
        }
    }
    let out = unsafe { &mut (*ctx).r };
    if !matches!(num, 0x07 | 0x0b | 0x26) {
        out[0] = r[0] as u32;
    }
    match num {
        0x01 => out[1] = address(r[1]),
        0x06 | 0x08 | 0x0c | 0x15 | 0x18 | 0x1f => out[1] = r[1] as u32,
        0x0e => out[1..4].copy_from_slice(&[r[1] as u32, r[2] as u32, (r[2] >> 32) as u32]),
        0x1e => out[1] = (r[0] >> 32) as u32,
        0x25 | 0x29 => {
            // Only these GetInfo selectors return addresses.
            let v = if num == 0x29 && r[0] == 0 && matches!(g[1], 2 | 4 | 12 | 14 | 19) {
                address(r[1]) as u64
            } else {
                r[1]
            };
            out[1] = v as u32;
            out[2] = (v >> 32) as u32;
        }
        0x45 => out[1..3].copy_from_slice(&[r[1] as u32, r[2] as u32]),
        _ => {}
    }
    unsafe { guest_applet_wait() };
}

type Custom = unsafe fn(*mut Context, Ptr);
enum Handler {
    Generic(&'static CStr),
    Custom(Custom),
}
struct Bridge {
    name: &'static CStr,
    host: &'static CStr,
    handler: Handler,
    force: bool,
}
impl Bridge {
    const fn signature(
        name: &'static CStr,
        host: &'static CStr,
        sig: &'static CStr,
        force: bool,
    ) -> Self {
        Self {
            name,
            host,
            handler: Handler::Generic(sig),
            force,
        }
    }
}

static GENERATED: &[Bridge] = include!(env!("FEO_ARM32_BRIDGES"));

// These macro-expanded signatures and pointer-width overrides take
// precedence over the sorted table generated by feo-compile.
macro_rules! sig {
    ($name:expr,$sig:expr) => {
        Bridge::signature($name, $name, $sig, false)
    };
    ($name:expr,$host:expr,$sig:expr) => {
        Bridge::signature($name, $host, $sig, true)
    };
}
macro_rules! custom {
    ($name:expr,$handler:expr,$force:expr) => {
        Bridge {
            name: $name,
            host: $name,
            handler: Handler::Custom($handler),
            force: $force,
        }
    };
    ($name:expr,$host:expr,$handler:expr,$force:expr) => {
        Bridge {
            name: $name,
            host: $host,
            handler: Handler::Custom($handler),
            force: $force,
        }
    };
}

static OVERRIDES: &[Bridge] = &[
    custom!(
        c"_ZN2nn2oe22PopNotificationMessageEv",
        pop_notification,
        true
    ),
    custom!(
        c"_ZN2nn2pl13GetSharedFontEPiPNS0_14SharedFontDataEiNS_8settings12LanguageCodeE",
        shared_font,
        true
    ),
    custom!(
        c"_ZN2nn2pl20GetSharedFontAddressENS0_14SharedFontTypeE",
        font_address,
        true
    ),
    custom!(
        c"_ZN2nn2vi15GetNativeWindowEPPvPKNS0_5LayerE",
        c"_ZN2nn2vi15GetNativeWindowEPPvPNS0_5LayerE",
        native_window,
        true
    ),
    custom!(
        c"_ZN2nn2vi15GetNativeWindowEPPvPNS0_5LayerE",
        native_window,
        true
    ),
    sig!(
        c"_ZN2nn3hid19GetTouchScreenStateILj16EEEvPNS0_16TouchScreenStateIXT_EEE",
        c"_ZN2nn3hid19GetTouchScreenStateILm16EEEvPNS0_16TouchScreenStateIXT_EEE",
        c"v:P"
    ),
    sig!(
        c"_ZN2nn3hid19GetTouchScreenStateILj1EEEvPNS0_16TouchScreenStateIXT_EEE",
        c"_ZN2nn3hid19GetTouchScreenStateILm1EEEvPNS0_16TouchScreenStateIXT_EEE",
        c"v:P"
    ),
    sig!(
        c"_ZN2nn3hid20GetTouchScreenStatesILj16EEEiPNS0_16TouchScreenStateIXT_EEEi",
        c"_ZN2nn3hid20GetTouchScreenStatesILm16EEEiPNS0_16TouchScreenStateIXT_EEEi",
        c"i:Pi"
    ),
    sig!(
        c"_ZN2nn3hid20GetTouchScreenStatesILj1EEEiPNS0_16TouchScreenStateIXT_EEEi",
        c"_ZN2nn3hid20GetTouchScreenStatesILm1EEEiPNS0_16TouchScreenStateIXT_EEEi",
        c"i:Pi"
    ),
    custom!(c"_ZN2nn5prepo10InitializeEv", ignored_setting, true),
    sig!(
        c"_ZN2nv18InitializeGraphicsEPvj",
        c"_ZN2nv18InitializeGraphicsEPvm",
        c"v:Pi"
    ),
    custom!(
        c"_ZN2nv18SetGraphicsAllocatorEPFPvjjS0_EPFvS0_S0_EPFS0_S0_jS0_ES0_",
        ignored_setting,
        true
    ),
    custom!(
        c"_ZN2nv27SetGraphicsDevtoolsAllocatorEPFPvjjS0_EPFvS0_S0_EPFS0_S0_jS0_ES0_",
        ignored_setting,
        true
    ),
    sig!(c"eglBindAPI", c"i:i"),
    custom!(c"eglChooseConfig", choose_config, false),
    sig!(c"eglCreateContext", c"i:iiiP"),
    custom!(c"eglCreateWindowSurface", create_surface, false),
    sig!(c"eglDestroyContext", c"i:ii"),
    sig!(c"eglDestroySurface", c"i:ii"),
    sig!(c"eglGetDisplay", c"i:i"),
    sig!(c"eglGetError", c"i:"),
    custom!(c"eglGetProcAddress", load_proc, false),
    sig!(c"eglInitialize", c"i:iPP"),
    sig!(c"eglMakeCurrent", c"i:iiii"),
    sig!(c"eglQueryString", c"S:ii"),
    sig!(c"eglSwapBuffers", c"i:ii"),
    sig!(c"eglSwapInterval", c"i:ii"),
    sig!(c"eglTerminate", c"i:i"),
    sig!(c"getenv", c"S:P"),
    sig!(c"glActiveTexture", c"v:i"),
    sig!(c"glAttachShader", c"v:ii"),
    sig!(c"glBindBuffer", c"v:ii"),
    sig!(c"glBindFramebuffer", c"v:ii"),
    sig!(c"glBindRenderbuffer", c"v:ii"),
    sig!(c"glBindTexture", c"v:ii"),
    sig!(c"glBindVertexArray", c"v:i"),
    sig!(c"glBlendEquationSeparate", c"v:ii"),
    sig!(c"glBlendFuncSeparate", c"v:iiii"),
    sig!(c"glBufferData", c"v:iiPi"),
    sig!(c"glBufferSubData", c"v:iiiP"),
    sig!(c"glCheckFramebufferStatus", c"i:i"),
    sig!(c"glClear", c"v:i"),
    sig!(c"glClearColor", c"v:ffff"),
    sig!(c"glClearDepthf", c"v:f"),
    sig!(c"glClearStencil", c"v:i"),
    sig!(c"glColorMask", c"v:iiii"),
    sig!(c"glCompileShader", c"v:i"),
    sig!(c"glCompressedTexImage2D", c"v:iiiiiiiP"),
    sig!(c"glCopyTexImage2D", c"v:iiiiiiii"),
    sig!(c"glCreateProgram", c"i:"),
    sig!(c"glCreateShader", c"i:i"),
    sig!(c"glCullFace", c"v:i"),
    custom!(c"glDebugMessageCallback", debug_callback, false),
    sig!(c"glDeleteBuffers", c"v:iP"),
    sig!(c"glDeleteFramebuffers", c"v:iP"),
    sig!(c"glDeleteProgram", c"v:i"),
    sig!(c"glDeleteRenderbuffers", c"v:iP"),
    sig!(c"glDeleteShader", c"v:i"),
    sig!(c"glDeleteTextures", c"v:iP"),
    sig!(c"glDeleteVertexArrays", c"v:iP"),
    sig!(c"glDepthFunc", c"v:i"),
    sig!(c"glDepthMask", c"v:i"),
    sig!(c"glDisable", c"v:i"),
    sig!(c"glDisableVertexAttribArray", c"v:i"),
    sig!(c"glDrawArrays", c"v:iii"),
    sig!(c"glDrawElements", c"v:iiiO"),
    sig!(c"glEnable", c"v:i"),
    sig!(c"glEnableVertexAttribArray", c"v:i"),
    sig!(c"glFinish", c"v:"),
    sig!(c"glFlush", c"v:"),
    sig!(c"glFramebufferRenderbuffer", c"v:iiii"),
    sig!(c"glFramebufferTexture2D", c"v:iiiii"),
    sig!(c"glFrontFace", c"v:i"),
    sig!(c"glGenBuffers", c"v:iP"),
    sig!(c"glGenFramebuffers", c"v:iP"),
    sig!(c"glGenRenderbuffers", c"v:iP"),
    sig!(c"glGenTextures", c"v:iP"),
    sig!(c"glGenVertexArrays", c"v:iP"),
    sig!(c"glGetAttribLocation", c"i:iP"),
    sig!(c"glGetError", c"i:"),
    sig!(c"glGetIntegerv", c"v:iP"),
    sig!(c"glGetProgramInfoLog", c"v:iiPP"),
    sig!(c"glGetProgramiv", c"v:iiP"),
    sig!(c"glGetRenderbufferParameteriv", c"v:iiP"),
    sig!(c"glGetShaderInfoLog", c"v:iiPP"),
    sig!(c"glGetShaderiv", c"v:iiP"),
    sig!(c"glGetString", c"S:i"),
    sig!(c"glGetStringi", c"S:ii"),
    sig!(c"glGetUniformLocation", c"i:iP"),
    sig!(c"glIsEnabled", c"i:i"),
    sig!(c"glLinkProgram", c"v:i"),
    sig!(c"glPixelStorei", c"v:ii"),
    sig!(c"glRenderbufferStorage", c"v:iiii"),
    sig!(c"glScissor", c"v:iiii"),
    custom!(c"glShaderSource", shader_source, false),
    sig!(c"glStencilFunc", c"v:iii"),
    sig!(c"glStencilMask", c"v:i"),
    sig!(c"glStencilOp", c"v:iii"),
    sig!(c"glTexImage2D", c"v:iiiiiiiiP"),
    sig!(c"glTexParameterf", c"v:iif"),
    sig!(c"glTexParameteri", c"v:iii"),
    sig!(c"glTexStorage2D", c"v:iiiii"),
    sig!(c"glTexSubImage2D", c"v:iiiiiiiiP"),
    sig!(c"glUniform1f", c"v:if"),
    sig!(c"glUniform1i", c"v:ii"),
    sig!(c"glUniform2f", c"v:iff"),
    sig!(c"glUniform4f", c"v:iffff"),
    sig!(c"glUniform4fv", c"v:iiP"),
    sig!(c"glUniformMatrix4fv", c"v:iiiP"),
    sig!(c"glUseProgram", c"v:i"),
    sig!(c"glVertexAttribPointer", c"v:iiiiiO"),
    sig!(c"glViewport", c"v:iiii"),
    custom!(c"glslcSetAllocator", ignored_setting, true),
    custom!(c"nvnBootstrapLoader", load_proc, true),
    custom!(c"nvnCommandBufferSetMemoryCallback", set_callback, false),
    custom!(c"nvnCommandBufferSetRenderTargets", set_targets, false),
    custom!(c"nvnDeviceGetProcAddress", device_proc, false),
    custom!(c"nvnDeviceInstallDebugCallback", ignored_setting, false),
    custom!(c"nvnMemoryPoolMapVirtual", map_virtual, false),
    custom!(c"nvnProgramSetShaders", shaders, false),
    custom!(c"nvnProgramSetShadersExt", shaders_ext, false),
    sig!(c"nvnVertexAttribStateGetFormat", c"v:PPZ"),
    custom!(c"nvnWindowBuilderSetNativeWindow", set_native_window, false),
    custom!(c"nvnWindowBuilderSetTextures", set_textures, false),
];

fn bridge(name: &CStr) -> Option<&'static Bridge> {
    for table in [OVERRIDES, GENERATED] {
        if let Ok(i) = table.binary_search_by(|b| b.name.cmp(name)) {
            return Some(&table[i]);
        }
    }
    None
}

// swforce entries have two trailing strings, swhle entries have none.
// Respect linker order, skip aliases with null functions and prefer force.
static HOST: LazyLock<HashMap<&'static CStr, usize>> = LazyLock::new(|| {
    let mut map = HashMap::new();
    for (section, stride) in [(c"swforce", 4), (c"swhle", 2)] {
        let mut len = 0;
        unsafe {
            let base = getsectiondata(
                &raw const __dso_handle,
                c"__DATA".as_ptr(),
                section.as_ptr(),
                &mut len,
            )
            .cast::<usize>();
            if base.is_null() {
                continue;
            }
            let words = std::slice::from_raw_parts(base, len / size_of::<usize>());
            for entry in words.chunks_exact(stride) {
                if entry[1] != 0 {
                    map.entry(CStr::from_ptr(entry[0] as Text))
                        .or_insert(entry[1]);
                }
            }
        }
    }
    map
});

fn resolve(name: &CStr) -> Ptr {
    if let Some(&p) = HOST.get(name) {
        return p as Ptr;
    }
    if !name.to_bytes().starts_with(b"nvn") || name == c"nvnBootstrapLoader" {
        return null_mut();
    }
    static GPA: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
    let mut lookup = GPA.load(Acquire);
    if lookup.is_null()
        && let Some(&boot) = HOST.get(c"nvnBootstrapLoader")
    {
        type Boot = unsafe extern "C" fn(Text) -> Ptr;
        unsafe {
            lookup = transmute::<usize, Boot>(boot)(c"nvnDeviceGetProcAddress".as_ptr());
        }
        GPA.store(lookup, Release);
    }
    if lookup.is_null() {
        return null_mut();
    }
    type Lookup = unsafe extern "C" fn(*const c_void, Text) -> Ptr;
    unsafe { transmute::<Ptr, Lookup>(lookup)(ptr::null(), name.as_ptr()) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arm32_hle_is_forced(raw: Text) -> i32 {
    let name = unsafe { CStr::from_ptr(raw) };
    i32::from(bridge(name).is_some_and(|b| {
        b.force && (matches!(b.handler, Handler::Custom(_)) || !resolve(b.host).is_null())
    }))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arm32_hle_implements(raw: Text) -> i32 {
    let name = unsafe { CStr::from_ptr(raw) };
    i32::from(bridge(name).is_some() || !resolve(name).is_null())
}

struct Slot {
    name: Arc<CStr>,
    bridge: Option<&'static Bridge>,
    function: Ptr,
    reported: AtomicBool,
}
// Registration is serialized. Dispatch reads one immutable slot without
// taking a lock, even if an HLE callback registers further names.
static REGISTERED: LazyLock<Mutex<HashMap<Arc<CStr>, u32>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static SLOTS: [AtomicPtr<Slot>; 65536] = [const { AtomicPtr::new(null_mut()) }; 65536];

#[unsafe(no_mangle)]
unsafe extern "C" fn arm32_hle_register(raw: Text) -> u32 {
    let name = unsafe { CStr::from_ptr(raw) };
    let mut slots = lock(&REGISTERED);
    if let Some(&addr) = slots.get(name) {
        return addr;
    }
    let id = slots.len() + 1;
    if id >= SLOTS.len() {
        fatal!(c"[dm] FATAL arm32: HLE slot overflow");
    }
    let b = bridge(name);
    let host = b.map_or(name, |b| b.host);
    let function = resolve(host);
    if function.is_null() && b.is_some_and(|e| matches!(e.handler, Handler::Generic(_))) {
        unsafe {
            dm_log(
                c"[dm] [RED] arm32: bridge %s -> host %s not found".as_ptr(),
                raw,
                host.as_ptr(),
            )
        };
    }
    let addr = HLE_BASE + id as u32 * 4;
    let name: Arc<CStr> = name.into();
    slots.insert(name.clone(), addr);
    let slot = Box::new(Slot {
        name,
        bridge: b,
        function,
        reported: AtomicBool::new(false),
    });
    SLOTS[id].store(Box::into_raw(slot), Release);
    addr
}

#[unsafe(no_mangle)]
unsafe extern "C" fn arm32_hle_dispatch(index: u32, ctx: *mut Context) {
    let Some(slot) = SLOTS
        .get(index as usize)
        .and_then(|s| unsafe { s.load(Acquire).as_ref() })
    else {
        fatal!(c"[dm] FATAL arm32: bad HLE slot %u", index);
    };
    if let Some(b) = slot.bridge {
        match b.handler {
            Handler::Custom(f) => return unsafe { f(ctx, slot.function) },
            Handler::Generic(sig) if !slot.function.is_null() => {
                return unsafe { marshal(ctx, slot.function, sig) };
            }
            _ => {}
        }
    }
    if !slot.reported.swap(true, Relaxed) {
        let suffix = if slot.function.is_null() {
            c" [not in host]"
        } else {
            c" [host fn exists, needs sig]"
        };
        unsafe {
            let r = (*ctx).r;
            dm_log(
                c"[dm] [RED] arm32 UNBRIDGED HLE: %s (r0=%#x r1=%#x r2=%#x r3=%#x lr=%#x)%s"
                    .as_ptr(),
                slot.name.as_ptr(),
                r[0],
                r[1],
                r[2],
                r[3],
                r[14],
                suffix.as_ptr(),
            );
        }
    }
    unsafe { (*ctx).r[0] = 0 };
}

// A zero slot is free. Small handles pass through except in the tagged
// range, where even a 32-bit input must be interned to avoid collisions.
const TAG: u32 = 0x4000_0000;
static HANDLES: Mutex<[u64; 4096]> = Mutex::new([0; 4096]);
fn intern(value: u64) -> u32 {
    if let Ok(small) = u32::try_from(value)
        && small & 0xf000_0000 != TAG
    {
        return small;
    }
    let mut handles = lock(&HANDLES);
    let Some(i) = handles[1..].iter().position(|&v| v == 0).map(|i| i + 1) else {
        fatal!(c"[dm] FATAL arm32: 64-bit opaque handle table full");
    };
    handles[i] = value;
    TAG | ((i as u32) << 4)
}

fn handle(token: u32, close: bool) -> u64 {
    let i = ((token & 0x0fff_fff0) >> 4) as usize;
    if token & 0xf000_000f != TAG || !(1..4096).contains(&i) {
        return token as u64;
    }
    let mut handles = lock(&HANDLES);
    let value = handles[i];
    if close {
        handles[i] = 0;
    }
    value
}

struct Arguments {
    gpr: [u32; 4],
    next: usize,
    vfp: [u32; 16],
    single: usize,
    sp: *mut u8,
    offset: usize,
}
impl Arguments {
    unsafe fn new(ctx: *mut Context) -> Self {
        unsafe {
            Self {
                gpr: ptr::read((&raw const (*ctx).r).cast()),
                next: 0,
                vfp: ptr::read((&raw const (*ctx).v).cast()),
                single: 0,
                sp: guest((*ctx).r[13]),
                offset: 0,
            }
        }
    }
    // GPR and VFP arguments share a single spill area. Wide arguments
    // start at an even register or the next doubleword on the stack.
    unsafe fn take(&mut self, fp: bool, wide: bool) -> u64 {
        let (regs, i) = if fp {
            (&self.vfp[..], &mut self.single)
        } else {
            (&self.gpr[..], &mut self.next)
        };
        if wide {
            *i = i.next_multiple_of(2);
        }
        if *i < regs.len() {
            let at = *i;
            *i += if wide { 2 } else { 1 };
            if wide {
                pair(regs[at], regs[at + 1])
            } else {
                u64::from(regs[at])
            }
        } else if wide {
            self.offset = self.offset.next_multiple_of(8) + 8;
            unsafe { self.sp.add(self.offset - 8).cast::<u64>().read_unaligned() }
        } else {
            self.offset += 4;
            unsafe { self.sp.add(self.offset - 4).cast::<u32>().read_unaligned() as u64 }
        }
    }
}

// A dynamically chosen host import has no single Rust function prototype.
// Supply its two AAPCS64 argument banks independently and collect both
// possible result registers. As in the host ABI, the last four integer
// arguments occupy 64-bit stack slots. Keep SP 16-byte aligned throughout.
unsafe fn invoke(function: Ptr, integer: &[u64; 12], fp: &[u64; 8]) -> (u64, u64) {
    let result: u64;
    let float: u64;
    unsafe {
        core::arch::asm!(
            "sub sp, sp, #32",
            "ldp x11, x12, [x9, #64]",
            "stp x11, x12, [sp]",
            "ldp x11, x12, [x9, #80]",
            "stp x11, x12, [sp, #16]",
            "ldp x0, x1, [x9]",
            "ldp x2, x3, [x9, #16]",
            "ldp x4, x5, [x9, #32]",
            "ldp x6, x7, [x9, #48]",
            "ldp d0, d1, [x10]",
            "ldp d2, d3, [x10, #16]",
            "ldp d4, d5, [x10, #32]",
            "ldp d6, d7, [x10, #48]",
            "blr x16",
            "add sp, sp, #32",
            in("x9") integer.as_ptr(),
            in("x10") fp.as_ptr(),
            in("x16") function,
            lateout("x0") result,
            lateout("v0") float,
            clobber_abi("C"),
        );
    }
    (result, float)
}

unsafe fn marshal(ctx: *mut Context, function: Ptr, sig: &CStr) {
    let mut args = unsafe { Arguments::new(ctx) };
    let mut integer = [0u64; 12];
    let mut fp = [0u64; 8];
    // Z and Q pass a widened output slot. The writeback address and
    // opaque-handle flag must survive nested guest calls.
    let mut outputs = [(0u64, 0u32, false); 4];
    let (mut ni, mut nf, mut no) = (0, 0, 0);
    let mut close = 0;
    let ret = sig.to_bytes()[0];
    let sret = if ret == b'R' {
        unsafe { args.take(false, false) as u32 }
    } else {
        0
    };
    for &kind in &sig.to_bytes()[2..] {
        let float = matches!(kind, b'f' | b'd');
        let value = unsafe { args.take(float, matches!(kind, b'l' | b'd')) };
        if float {
            fp[nf] = value;
            nf += 1;
            continue;
        }
        let word = value as u32;
        integer[ni] = match kind {
            b'i' | b'l' => value,
            b's' => word as i32 as u64,
            b'O' if word < MOD_START => value, // GL buffer offset
            b'P' | b'O' => guest(word) as u64,
            b'H' | b'X' => {
                if kind == b'X' {
                    close = word;
                }
                handle(word, false)
            }
            b'Z' | b'Q' if word == 0 => 0,
            b'Z' | b'Q' => {
                let initial = unsafe { guest(word).cast::<u32>().read_unaligned() };
                outputs[no] = (initial as u64, word, kind == b'Q');
                no += 1;
                (&raw mut outputs[no - 1].0) as u64
            }
            _ => fatal!(c"[dm] FATAL arm32_marshal: bad sig '%s'", sig.as_ptr()),
        };
        ni += 1;
    }
    let (result, float) = unsafe { invoke(function, &integer, &fp) };
    if close != 0 {
        handle(close, true);
    }
    for &(value, dst, opaque) in &outputs[..no] {
        let val = if opaque { intern(value) } else { value as u32 };
        unsafe { guest(dst).cast::<u32>().write_unaligned(val) };
    }
    unsafe {
        match ret {
            b'i' => (*ctx).r[0] = result as u32,
            b'l' => {
                (*ctx).r[0] = result as u32;
                (*ctx).r[1] = (result >> 32) as u32;
            }
            b'f' => (*ctx).v[0] = float as u32,
            b'd' => {
                (*ctx).v[0] = float as u32;
                (*ctx).v[1] = (float >> 32) as u32;
            }
            b'R' => {
                if sret != 0 {
                    guest(sret).cast::<u64>().write_unaligned(result);
                }
                (*ctx).r[0] = sret;
            }
            b'P' => (*ctx).r[0] = address(result),
            b'S' => (*ctx).r[0] = arm32_dup_str(result as Text),
            _ => {}
        }
    }
}

// Special layouts which cannot be expressed by a flat signature.
macro_rules! target {
    ($p:expr, $ty:ty) => {{
        if $p.is_null() {
            fatal!(c"[dm] FATAL arm32: missing custom host import");
        }
        // SAFETY: each override supplies its specific registered C ABI.
        unsafe { transmute::<Ptr, $ty>($p) }
    }};
}

fn count(n: u32, max: i32) -> i32 {
    (n as i32).clamp(0, max)
}

unsafe fn pointers<const N: usize>(src: u32, n: i32) -> [Ptr; N] {
    let mut array = [null_mut(); N];
    if src != 0 {
        for (i, p) in array[..n as usize].iter_mut().enumerate() {
            *p = guest(unsafe { guest(src).cast::<u32>().add(i).read_unaligned() }).cast();
        }
    }
    array
}

unsafe fn stack(r: &[u32; 16], word: usize) -> u32 {
    unsafe { guest(r[13]).cast::<u32>().add(word).read_unaligned() }
}

unsafe fn pop_notification(ctx: *mut Context, _: Ptr) {
    unsafe {
        dm_thread_native_wait(1);
        (*ctx).r[0] = arm32_pop_notification();
        dm_thread_native_wait(0);
    }
}

unsafe fn proc(ctx: *mut Context, index: usize) {
    unsafe {
        let name = guest((*ctx).r[index]);
        (*ctx).r[0] = if name.is_null() || *name == 0 {
            0
        } else {
            arm32_hle_register(name.cast())
        };
    }
}

unsafe fn load_proc(ctx: *mut Context, _: Ptr) {
    unsafe { proc(ctx, 0) }
}

unsafe fn device_proc(ctx: *mut Context, _: Ptr) {
    unsafe { proc(ctx, 1) }
}

// Native allocation and debug callback setters cannot take a guest
// function pointer. Match the SDK return conventions without installing it.
unsafe fn ignored_setting(ctx: *mut Context, _: Ptr) {
    unsafe { (*ctx).r[0] = 0 }
}

unsafe fn debug_callback(_: *mut Context, _: Ptr) {}

unsafe fn shader_source(ctx: *mut Context, f: Ptr) {
    let call = target!(f, unsafe extern "C" fn(u32, i32, *const Ptr, *const i32));
    unsafe {
        let r = (*ctx).r;
        let n = count(r[1], 64);
        let sources = pointers::<64>(r[2], n);
        call(r[0], n, sources.as_ptr(), guest(r[3]).cast());
    }
}

unsafe fn choose_config(ctx: *mut Context, f: Ptr) {
    let call = target!(
        f,
        unsafe extern "C" fn(Ptr, *const i32, *mut Ptr, i32, *mut i32) -> u32
    );
    unsafe {
        let r = (*ctx).r;
        let n = count(r[3], 32);
        let mut configs = [null_mut(); 32];
        let out = guest(r[2]).cast::<u32>();
        let len = guest(stack(&r, 0)).cast::<i32>();
        let ok = call(
            r[0] as Ptr,
            guest(r[1]).cast(),
            if out.is_null() {
                null_mut()
            } else {
                configs.as_mut_ptr()
            },
            n,
            len,
        );
        if ok != 0 && !out.is_null() && !len.is_null() {
            for (i, &p) in configs[..len.read_unaligned().clamp(0, n) as usize]
                .iter()
                .enumerate()
            {
                out.add(i).write_unaligned(p as u32);
            }
        }
        (*ctx).r[0] = ok;
    }
}

unsafe fn native_window(ctx: *mut Context, f: Ptr) {
    let call = target!(f, unsafe extern "C" fn(*mut Ptr, Ptr) -> u32);
    unsafe {
        let r = (*ctx).r;
        let mut window = null_mut();
        let result = call(&mut window, guest(r[1]).cast());
        if result == 0 && r[0] != 0 {
            let token = arm32_alloc_aux(16, 8);
            guest(token).cast::<Ptr>().write(window);
            guest(r[0]).cast::<u32>().write_unaligned(token);
        }
        (*ctx).r[0] = result;
    }
}

unsafe fn window(token: u32) -> Ptr {
    if token == 0 {
        null_mut()
    } else {
        unsafe { guest(token).cast::<Ptr>().read_unaligned() }
    }
}

unsafe fn create_surface(ctx: *mut Context, f: Ptr) {
    let call = target!(f, unsafe extern "C" fn(Ptr, Ptr, Ptr, *const i32) -> Ptr);
    unsafe {
        let r = (*ctx).r;
        (*ctx).r[0] = call(r[0] as Ptr, r[1] as Ptr, window(r[2]), guest(r[3]).cast()) as u32;
    }
}

unsafe fn set_native_window(ctx: *mut Context, f: Ptr) {
    let call = target!(f, unsafe extern "C" fn(Ptr, Ptr));
    unsafe { call(guest((*ctx).r[0]).cast(), window((*ctx).r[1])) }
}

unsafe fn set_textures(ctx: *mut Context, f: Ptr) {
    let call = target!(f, unsafe extern "C" fn(Ptr, i32, *mut Ptr));
    unsafe {
        let r = (*ctx).r;
        let n = count(r[1], 16);
        let mut textures = pointers::<16>(r[2], n);
        call(guest(r[0]).cast(), n, textures.as_mut_ptr());
    }
}

unsafe fn set_targets(ctx: *mut Context, f: Ptr) {
    let call = target!(
        f,
        unsafe extern "C" fn(Ptr, i32, *mut Ptr, *mut Ptr, Ptr, Ptr)
    );
    unsafe {
        let r = (*ctx).r;
        let n = count(r[1], 8);
        let mut colors = pointers::<8>(r[2], n);
        let mut views = pointers::<8>(r[3], n);
        call(
            guest(r[0]).cast(),
            n,
            if r[2] != 0 {
                colors.as_mut_ptr()
            } else {
                null_mut()
            },
            if r[3] != 0 {
                views.as_mut_ptr()
            } else {
                null_mut()
            },
            guest(stack(&r, 0)).cast(),
            guest(stack(&r, 1)).cast(),
        );
    }
}

// Both guest shader records have a 16-byte stride. Widen control and
// optional extension pointers but keep the 64-bit GPU address intact.
unsafe fn shader_data<const N: usize>(addr: u32, n: i32) -> [[u64; N]; 8] {
    let mut data = [[0; N]; 8];
    if addr != 0 {
        for (i, row) in data[..n as usize].iter_mut().enumerate() {
            let [lo, hi, control, ext] =
                unsafe { guest(addr).cast::<[u32; 4]>().add(i).read_unaligned() };
            row[0] = pair(lo, hi);
            row[1] = guest(control) as u64;
            if N == 3 {
                row[2] = guest(ext) as u64;
            }
        }
    }
    data
}

unsafe fn shaders(ctx: *mut Context, f: Ptr) {
    let call = target!(f, unsafe extern "C" fn(Ptr, i32, *const c_void) -> u8);
    unsafe {
        let r = (*ctx).r;
        let n = count(r[1], 8);
        let data = shader_data::<2>(r[2], n);
        (*ctx).r[0] = call(guest(r[0]).cast(), n, data.as_ptr().cast()) as u32;
    }
}

unsafe fn shaders_ext(ctx: *mut Context, f: Ptr) {
    let call = target!(f, unsafe extern "C" fn(Ptr, i32, *const c_void) -> u32);
    unsafe {
        let r = (*ctx).r;
        let n = if r[1] <= 8 { r[1] as i32 } else { 0 };
        let data = shader_data::<3>(r[2], n);
        (*ctx).r[0] = call(guest(r[0]).cast(), n, data.as_ptr().cast());
    }
}

unsafe fn map_virtual(ctx: *mut Context, f: Ptr) {
    let call = target!(f, unsafe extern "C" fn(Ptr, i32, *const c_void) -> u32);
    // NVNmappingRequest keeps the same 40-byte stride. Replace only
    // the first pointer plus its original four bytes of alignment padding.
    type Request = [u64; 5];
    let r = unsafe { (*ctx).r };
    let n = r[1] as i32;
    let mut local = [[0; 5]; 64];
    let mut heap = Vec::new();
    let requests = if n <= 0 || r[2] == 0 {
        None
    } else if n <= 64 {
        Some(&mut local[..n as usize])
    } else if heap.try_reserve_exact(n as usize).is_ok() {
        heap.resize(n as usize, [0; 5]);
        Some(heap.as_mut_slice())
    } else {
        None
    };
    unsafe {
        let data = requests.map_or(ptr::null(), |rows| {
            let src = guest(r[2]).cast::<Request>();
            for (i, row) in rows.iter_mut().enumerate() {
                *row = src.add(i).read_unaligned();
                row[0] = guest(row[0] as u32) as u64;
            }
            rows.as_ptr().cast()
        });
        (*ctx).r[0] = call(guest(r[0]).cast(), n, data);
    }
}

type MemoryCallback = unsafe extern "C" fn(Ptr, i32, usize, Ptr);
static CALLBACKS: Mutex<[(usize, u32); 128]> = Mutex::new([(0, 0); 128]);
unsafe extern "C" fn memory_callback(object: Ptr, event: i32, min_size: usize, data: Ptr) {
    let entry = lock(&CALLBACKS)
        .iter()
        .find(|&&(obj, _)| obj == object as usize)
        .map_or(0, |v| v.1);
    if entry != 0 {
        arm32_call(
            entry,
            address(object as u64),
            event as u32,
            min_size as u32,
            address(data as u64),
        );
    }
}

unsafe fn set_callback(ctx: *mut Context, f: Ptr) {
    let call = target!(f, unsafe extern "C" fn(Ptr, Option<MemoryCallback>));
    let r = unsafe { (*ctx).r };
    let object = guest(r[0]).cast();
    let entry = r[1];
    {
        let mut callbacks = lock(&CALLBACKS);
        let slot = callbacks
            .iter()
            .position(|v| v.0 == object as usize)
            .or_else(|| callbacks.iter().position(|v| v.0 == 0));
        if let Some(i) = slot {
            callbacks[i] = if entry == 0 {
                (0, 0)
            } else {
                (object as usize, entry)
            };
        }
    }
    unsafe {
        call(
            object,
            if entry == 0 {
                None
            } else {
                Some(memory_callback)
            },
        )
    }
}

static MIRRORS: Mutex<Vec<(usize, u32)>> = Mutex::new(Vec::new());
unsafe fn mirror(data: *const u8, size: usize) -> u32 {
    if data.is_null() || size == 0 {
        return 0;
    }
    let mut mirrors = lock(&MIRRORS);
    if let Some(v) = mirrors.iter().find(|v| v.0 == data as usize) {
        return v.1;
    }
    let at = arm32_alloc_aux(size, PAGE as usize);
    unsafe { ptr::copy_nonoverlapping(data, guest(at), size) };
    if mirrors.len() < 16 {
        mirrors.push((data as usize, at));
    }
    at
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Font {
    kind: u32,
    pad: u32,
    data: *const u8,
    size: usize,
}

unsafe fn shared_font(ctx: *mut Context, f: Ptr) {
    let call = target!(
        f,
        unsafe extern "C" fn(*mut i32, *mut Font, i32, u64) -> u32
    );
    unsafe {
        let r = (*ctx).r;
        let len = guest(r[0]).cast::<i32>();
        let out = guest(r[1]).cast::<[u32; 3]>();
        let n = count(r[2], 16);
        let lang = pair(stack(&r, 0), stack(&r, 1));
        let mut fonts = [Font::default(); 16];
        let ok = call(len, fonts.as_mut_ptr(), n, lang);
        if ok != 0 && !out.is_null() && !len.is_null() {
            for (i, font) in fonts[..len.read_unaligned().clamp(0, n) as usize]
                .iter()
                .enumerate()
            {
                out.add(i).write_unaligned([
                    font.kind,
                    mirror(font.data, font.size),
                    font.size as u32,
                ]);
            }
        }
        (*ctx).r[0] = ok;
    }
}

unsafe fn font_address(ctx: *mut Context, f: Ptr) {
    let call = target!(f, unsafe extern "C" fn(i32) -> *const u8);
    let kind = unsafe { (*ctx).r[0] as i32 };
    let data = unsafe { call(kind) };
    let get_size = resolve(c"_ZN2nn2pl17GetSharedFontSizeENS0_14SharedFontTypeE");
    let size = if get_size.is_null() {
        0
    } else {
        let size_fn = target!(get_size, unsafe extern "C" fn(i32) -> u32);
        unsafe { size_fn(kind) }
    };
    unsafe { (*ctx).r[0] = mirror(data, size as usize) };
}

#[unsafe(no_mangle)]
extern "C" fn arm32_teardown() {
    // No worker, callback or translated thread remains at this point.
    unsafe {
        (&raw mut g_arm32_mod_dir).write_bytes(0, 1);
        feo_sdk_worker_reset();
    }
    AUX_NEXT.store(AUX, Relaxed);
    READY.set(false);
    {
        let mut pages = lock(&TLS_PAGES);
        pages.used = 0;
        pages.count = 0;
    }
    lock(&STRINGS).clear();
    lock(&HANDLES).fill(0);
    lock(&MIRRORS).clear();
    lock(&CALLBACKS).fill((0, 0));
    {
        let mut slots = lock(&REGISTERED);
        for slot in SLOTS.iter().skip(1).take(slots.len()) {
            let p = slot.swap(null_mut(), Relaxed);
            unsafe { drop(Box::from_raw(p)) };
        }
        slots.clear();
    }
    unsafe {
        if !g_guest32_base.is_null() {
            // A surviving launcher thread must not retain a pointer into
            // the old window or return its page to a later session.
            let tlr = pthread_getspecific(g_keytlr) as usize;
            if tlr.wrapping_sub(g_guest32_base as usize) < WINDOW {
                pthread_setspecific(g_keytlr, ptr::null());
            }
            pthread_key_delete(TLS_KEY);
            munmap(g_guest32_base.cast(), WINDOW);
            g_guest32_base = null_mut();
        }
        g_is_arm32 = 0;
    }
}
