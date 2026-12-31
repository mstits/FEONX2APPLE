// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Runtime module services. The host loader owns the stable module table,
//! relocation and symbol order. The SDK retains its image and work buffer.
use crate::force::{Entry, service};
use core::{
    ffi::{c_char, c_void},
    mem::{MaybeUninit, offset_of},
    ptr,
    sync::atomic::{AtomicI32, AtomicU32, Ordering},
};
use std::sync::Mutex;

type Ptr = *mut c_void;
type Text = *const c_char;
type Out = *mut usize;
const FAIL: u32 = 22 | (1 << 9);
const NOT_NRO: u32 = 0x816;
const NOT_FOUND: u32 = 0xa16;
static LOAD_LOCK: Mutex<()> = Mutex::new(());

// Only read immutable fields and the atomic activation flag in dm.h.
// Never borrow the entire record while the loader may update other fields.
#[repr(C)]
struct Module {
    name: [c_char; 16],
    _dir: MaybeUninit<usize>,
    base: usize,
    _size: MaybeUninit<usize>,
    guest_size: usize,
    _layout: MaybeUninit<[u8; 2376]>,
    init: usize,
    _arrays: MaybeUninit<[u8; 16]>,
    fini: usize,
    nro: i32,
    loaded: AtomicI32,
    _manifest: MaybeUninit<[u8; 36]>,
    nro_size: u32,
    _runtime: MaybeUninit<[u8; 112]>,
}

#[repr(C)]
struct Handle {
    module: *mut Module,
    state: u32,
    _pad: MaybeUninit<u32>,
    image: *const u8,
    buffer: Ptr,
}
const _: () = {
    assert!(size_of::<Module>() == 2616 && align_of::<Module>() == 8);
    assert!(offset_of!(Module, base) == 24 && offset_of!(Module, guest_size) == 40);
    assert!(offset_of!(Module, init) == 2424 && offset_of!(Module, fini) == 2448);
    assert!(offset_of!(Module, nro) == 2456 && offset_of!(Module, loaded) == 2460);
    assert!(offset_of!(Module, nro_size) == 2500);
    assert!(size_of::<Handle>() == 32 && offset_of!(Handle, state) == 8);
    assert!(offset_of!(Handle, image) == 16 && offset_of!(Handle, buffer) == 24);
};

unsafe extern "C" {
    static mut g_mod: *mut Module;
    static mut g_nmod: i32;
    fn module_of(address: *const c_void) -> Ptr;
    fn guest_module_sym(base: usize, name: Text) -> Ptr;
    fn guest_lookup_symbol(name: Text) -> Ptr;
    fn guest_next_sym(caller: *const c_void, name: Text) -> Ptr;
    fn module_sym(module: Ptr, name: Text) -> Ptr;
    fn hle_implements(name: Text) -> i32;
    fn resolve_import(module: Ptr, name: Text) -> u64;
    fn dm_bigstack_caller(address: Ptr) -> Ptr;
    fn dm_thread_service_connect();
    fn dm_log(format: Text, ...);
    fn nro_refused(id: *const u8) -> i32;
    fn nro_find(id: *const u8) -> Ptr;
    fn nro_load(module: *mut Module);
    fn nro_unload(module: *mut Module);
    fn CC_SHA256(bytes: *const c_void, count: u32, id: *mut u8) -> *mut u8;
    fn getenv(name: Text) -> *mut c_char;
    fn snprintf(out: *mut c_char, cap: usize, format: Text, ...) -> i32;
    fn fopen(path: Text, mode: Text) -> Ptr;
    fn fwrite(p: *const c_void, size: usize, n: usize, stream: Ptr) -> usize;
    fn fclose(file: Ptr) -> i32;
    fn rename(from: Text, to: Text) -> i32;
    fn fflush(file: Ptr) -> i32;
    fn _exit(status: i32) -> !;
}

unsafe extern "C" fn initialize() -> u32 {
    unsafe {
        dm_log(c"[dm] init takeover: ro::Initialize (no-op)".as_ptr());
        dm_thread_service_connect();
    }
    0
}
extern "C" fn finalize() {}

unsafe extern "C" fn module_range(base: Out, size: Out, address: usize) -> bool {
    // SAFETY: The loader returns a stable record or null. Its mapping may
    // contain extra pages outside the guest's visible address range.
    unsafe {
        let m = module_of(address as *const c_void).cast::<Module>();
        if m.is_null()
            || (*m).loaded.load(Ordering::Acquire) == 0
            || address.wrapping_sub((*m).base) >= (*m).guest_size
        {
            return false;
        }
        base.write((*m).base);
        size.write((*m).guest_size);
    }
    true
}

unsafe fn symbol_result(out: Out, symbol: Ptr, failure: u32) -> u32 {
    if symbol.is_null() {
        return failure;
    }
    if !out.is_null() {
        unsafe { out.write(symbol.addr()) };
    }
    0
}

unsafe extern "C" fn at_base(out: Out, base: usize, name: Text) -> u32 {
    if name.is_null() {
        return NOT_FOUND;
    }
    unsafe { symbol_result(out, guest_module_sym(base, name), NOT_FOUND) }
}

// Save the return PC before the Rust prologue can overwrite LR. The stack
// trampoline maps its own return PC back to the original guest call site.
#[unsafe(naked)]
unsafe extern "C" fn next(out: Out, name: Text) -> u32 {
    core::arch::naked_asm!("mov x2, x30", "b {lookup}", lookup = sym next_from);
}

unsafe extern "C" fn next_from(out: Out, name: Text, pc: Ptr) -> u32 {
    if name.is_null() {
        return NOT_FOUND;
    }
    unsafe { symbol_result(out, guest_next_sym(dm_bigstack_caller(pc), name), NOT_FOUND) }
}

fn label(name: Text) -> Text {
    if name.is_null() {
        c"(null)".as_ptr()
    } else {
        name
    }
}

unsafe extern "C" fn lookup(out: Out, name: Text) -> u32 {
    static LOGGED: AtomicU32 = AtomicU32::new(0);
    static MISSING: AtomicU32 = AtomicU32::new(0);
    // SAFETY: Names are null or terminated strings. A Vulkan fallback
    // must already have a provider, to avoid allocating an import stub.
    unsafe {
        let mut found = ptr::null_mut();
        if !name.is_null() {
            found = guest_lookup_symbol(name);
            if found.is_null()
                && *name == b'v' as c_char
                && *name.add(1) == b'k' as c_char
                && hle_implements(name) != 0
            {
                found = resolve_import(ptr::null_mut(), name) as Ptr;
            }
        }
        if LOGGED.fetch_add(1, Ordering::Relaxed) < 40 {
            dm_log(
                c"[dm] ro::LookupSymbol %s → %p".as_ptr(),
                label(name),
                found,
            );
        }
        if found.is_null() && MISSING.fetch_add(1, Ordering::Relaxed) == 0 {
            dm_log(
                c"[dm] [RED] ro::LookupSymbol cannot find %s (first case)".as_ptr(),
                label(name),
            );
        }
        symbol_result(out, found, FAIL)
    }
}

unsafe fn active(handle: *const Handle) -> Option<*mut Module> {
    // SAFETY: Never dereference the guest-supplied module pointer. Validate
    // its index and alignment, then use the loader's pointer provenance.
    unsafe {
        if handle.is_null() || (*handle).state != 1 || g_mod.is_null() {
            return None;
        }
        let offset = (*handle).module.addr().checked_sub(g_mod.addr())?;
        let index = offset / size_of::<Module>();
        if !offset.is_multiple_of(size_of::<Module>()) || index >= g_nmod.max(0) as usize {
            return None;
        }
        let m = g_mod.add(index);
        ((*m).nro != 0 && (*m).loaded.load(Ordering::Acquire) != 0).then_some(m)
    }
}

unsafe extern "C" fn in_module(out: Out, handle: *const Handle, name: Text) -> u32 {
    static INVALID: AtomicU32 = AtomicU32::new(0);
    static MISSING: AtomicU32 = AtomicU32::new(0);
    unsafe {
        let Some(m) = active(handle) else {
            if INVALID.fetch_add(1, Ordering::Relaxed) == 0 {
                dm_log(
                    c"[dm] [RED] ro::LookupModuleSymbol %s: not a loaded module".as_ptr(),
                    label(name),
                );
            }
            return FAIL;
        };
        let found = if name.is_null() {
            ptr::null_mut()
        } else {
            module_sym(m.cast(), name)
        };
        if found.is_null() && MISSING.fetch_add(1, Ordering::Relaxed) < 8 {
            dm_log(c"[dm] ro::LookupModuleSymbol %s: not defined in that module (failure, as on Horizon)".as_ptr(), label(name));
        }
        symbol_result(out, found, FAIL)
    }
}

// These SDK interfaces supply pointers without lengths. Callers keep the
// headers and their declared data ranges readable for the entire call.
unsafe fn word(image: *const u8, offset: usize) -> u32 {
    unsafe { image.add(offset).cast::<u32>().read_unaligned() }
}
unsafe fn is_nro(image: *const u8) -> bool {
    !image.is_null() && unsafe { word(image, 0x10) } == u32::from_le_bytes(*b"NRO0")
}

unsafe extern "C" fn buffer_size(out: Out, image: *const u8) -> u32 {
    if !unsafe { is_nro(image) } {
        return NOT_NRO;
    }
    if !out.is_null() {
        unsafe { out.write(word(image, 0x38) as usize) };
    }
    0
}

fn hex(id: &[u8], out: &mut [u8]) {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    for (&byte, pair) in id.iter().zip(out.as_chunks_mut::<2>().0.iter_mut()) {
        pair[0] = DIGITS[(byte >> 4) as usize];
        pair[1] = DIGITS[(byte & 15) as usize];
    }
}

// Keep path buffers out of the normal guest stack frame. Publish a complete
// file only after closing the temporary file, then end this preparation run.
#[cold]
#[inline(never)]
unsafe fn capture(dir: Text, image: *const u8, len: u32, id: &[u8; 32]) -> ! {
    let mut text = [0u8; 65];
    hex(id, &mut text);
    let mut path = [0; 1024];
    let mut tmp = [0; 1040];
    unsafe {
        snprintf(
            path.as_mut_ptr(),
            path.len(),
            c"%s/%s.nro".as_ptr(),
            dir,
            text.as_ptr(),
        );
        snprintf(
            tmp.as_mut_ptr(),
            tmp.len(),
            c"%s.partial".as_ptr(),
            path.as_ptr(),
        );
        let file = fopen(tmp.as_ptr(), c"wb".as_ptr());
        if file.is_null()
            || fwrite(image.cast(), 1, len as usize, file) != len as usize
            || fclose(file) != 0
            || rename(tmp.as_ptr(), path.as_ptr()) != 0
        {
            dm_log(
                c"[dm] FATAL DM_NRO_CAPTURE: cannot write %s".as_ptr(),
                path.as_ptr(),
            );
            std::process::abort();
        }
        dm_log(
            c"[dm] ro::LoadModule: captured %s (%u bytes)".as_ptr(),
            path.as_ptr(),
            len,
        );
        fflush(ptr::null_mut());
        _exit(0)
    }
}

unsafe fn callback(base: usize, offset: usize) {
    if offset != 0 {
        // SAFETY: The loader supplies a callable DT_INIT or DT_FINI entry.
        let call = unsafe {
            core::mem::transmute::<usize, unsafe extern "C" fn()>(base.wrapping_add(offset))
        };
        unsafe { call() };
    }
}

unsafe extern "C" fn load(
    handle: *mut Handle,
    image: *const u8,
    buffer: Ptr,
    size: usize,
    flags: i32,
) -> u32 {
    if !unsafe { is_nro(image) } {
        return NOT_NRO;
    }
    let len = unsafe { word(image, 0x18) };
    let mut id = [0; 32];
    unsafe { CC_SHA256(image.cast(), len, id.as_mut_ptr()) };
    let mut prefix = [0u8; 17];
    hex(&id[..8], &mut prefix);
    let text = prefix.as_ptr();
    // SAFETY: The manifest stays live until teardown. Only the loader
    // changes module activation and SDK handles belong to the calling guest.
    unsafe {
        if nro_refused(id.as_ptr()) != 0 {
            dm_log(c"[dm] ro::LoadModule: refused %s… (%u bytes): legacy refused row in nro.tsv, not loaded; repack to load".as_ptr(), text, len);
            return FAIL;
        }
        let guard = LOAD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let m = nro_find(id.as_ptr()).cast::<Module>();
        if m.is_null() {
            let dir = getenv(c"DM_NRO_CAPTURE".as_ptr());
            if !dir.is_null() {
                capture(dir, image, len, &id);
            }
            drop(guard);
            dm_log(c"[dm] [RED] ro::LoadModule: no rewritten NRO with SHA-256 %s… (%u bytes): it is not in the patched modules' nro.tsv".as_ptr(), text, len);
            return FAIL;
        }
        let name = (*m).name.as_ptr();
        if (*m).loaded.load(Ordering::Acquire) != 0 {
            drop(guard);
            dm_log(
                c"[dm] [RED] ro::LoadModule: %s (%s…) is loaded already".as_ptr(),
                name,
                text,
            );
            return FAIL;
        }
        if (*m).nro_size != len {
            dm_log(
                c"[dm] [RED] ro::LoadModule: %s is %u bytes, nro.tsv says %u".as_ptr(),
                name,
                len,
                (*m).nro_size,
            );
        }
        nro_load(m);
        if !handle.is_null() {
            (*handle).module = m;
            (*handle).state = 1;
            (*handle).image = image;
            (*handle).buffer = buffer;
        }
        drop(guard);
        let bind = if flags & 1 == 0 { c"lazy" } else { c"now" };
        let init = if (*m).init == 0 { c"none" } else { c"called" };
        dm_log(
            c"[dm] ro::LoadModule %s (SHA-256 %s…, %u bytes, buffer %#zx, bind %s): init %s"
                .as_ptr(),
            name,
            text,
            len,
            size,
            bind.as_ptr(),
            init.as_ptr(),
        );
        callback((*m).base, (*m).init);
    }
    0
}

unsafe extern "C" fn load_v19(
    handle: *mut Handle,
    image: *const u8,
    buffer: Ptr,
    size: usize,
    flags: i32,
    _extra: i32,
) -> u32 {
    unsafe { load(handle, image, buffer, size, flags) }
}

unsafe extern "C" fn unload(handle: *mut Handle) {
    unsafe {
        let Some(m) = active(handle) else {
            dm_log(
                c"[dm] [RED] ro::UnloadModule: not a loaded module (%p)".as_ptr(),
                handle,
            );
            return;
        };
        callback((*m).base, (*m).fini);
        let _guard = LOAD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        nro_unload(m);
        (*handle).state = 0;
        (*handle).module = ptr::null_mut();
    }
}

unsafe extern "C" fn register(_info: Ptr, record: *const u8) -> u32 {
    static LOGGED: AtomicU32 = AtomicU32::new(0);
    // SAFETY: Registration records contain a byte offset and a table of
    // fixed-size module IDs. Version one extends the header by 0x180.
    unsafe {
        if record.is_null() || word(record, 0) != u32::from_le_bytes(*b"NRR0") {
            return FAIL;
        }
        let header = if *record.add(5) == 1 { 0x4c0 } else { 0x340 };
        let offset = word(record, header) as usize;
        let count = word(record, header + 4);
        let mut refused = 0u32;
        for i in 0..count {
            refused += nro_refused(record.add(offset + 32 * i as usize)) as u32;
        }
        if count != 0 && refused == count {
            dm_log(c"[dm] ro::RegisterModuleInfo: refused an NRR whose %u hash(es) are legacy refused rows in nro.tsv; repack to load".as_ptr(), count);
            return FAIL;
        }
        if LOGGED.fetch_add(1, Ordering::Relaxed) < 20 {
            dm_log(
                c"[dm] ro::RegisterModuleInfo: NRR with %u hashes".as_ptr(),
                count,
            );
        }
    }
    0
}

extern "C" fn unregister(_info: Ptr) {}

// A loaded module's own definition takes precedence over this fallback.
extern "C" fn eos_initialize(_options: *const c_void) -> i32 {
    unsafe { dm_log(c"[dm] EOS_Initialize: offline, returning EOS_NotImplemented".as_ptr()) };
    16
}
#[repr(C)]
struct Import {
    name: Text,
    function: *const c_void,
}
// SAFETY: Both pointers refer to immutable, static data or executable text.
unsafe impl Sync for Import {}
const _: () = assert!(size_of::<Import>() == 16 && align_of::<Import>() == 8);

#[unsafe(no_mangle)]
#[unsafe(link_section = "__DATA,swhle")]
static feo_eos_services: [Import; 1] = [Import {
    name: c"EOS_Initialize".as_ptr(),
    function: eos_initialize as *const c_void,
}];

// Only load and unload must run on the original caller stack. Their guest
// callbacks can switch coroutines or reenter these services.
#[unsafe(no_mangle)]
#[unsafe(link_section = "__DATA,swforce")]
static feo_ro_services: [Entry; 13] = [
    service!(c"_ZN2nn2ro10InitializeEv", c"connect to the ldr:ro service; the host has none, symbol lookups search the loaded modules directly", initialize() -> u32),
    service!(c"_ZN2nn2ro21GetModuleAddressRangeEPmS1_m", c"find the loaded guest module containing an address", module_range(Out, Out, usize) -> bool),
    service!(c"_ZN2nn2ro18LookupModuleSymbolEPmmPKc", c"look up a definition in the module at this exact base", at_base(Out, usize, Text) -> u32),
    service!(c"_ZN2nn2ro12LookupSymbolEPmPKc", c"look up a definition by name in the loaded modules or the host Vulkan driver", lookup(Out, Text) -> u32),
    service!(c"_ZN2nn2ro16LookupNextSymbolEPmPKc", c"look up a definition after the calling module in load order", next(Out, Text) -> u32),
    service!(c"_ZN2nn2ro18LookupModuleSymbolEPmPKNS0_6ModuleEPKc", c"look up a definition by name in one loaded NRO", in_module(Out, *const Handle, Text) -> u32),
    service!(c"_ZN2nn2ro13GetBufferSizeEPmPKv", c"the bss size from the NRO header, as the SDK computes it", buffer_size(Out, *const u8) -> u32),
    Entry::new(c"_ZN2nn2ro10LoadModuleEPNS0_6ModuleEPKvPvmi", load as *const c_void, c"load an NRO rewritten offline (loader.c): found by the image's SHA-256, relocated against the loaded modules, its init called"),
    Entry::new(c"_ZN2nn2ro10LoadModuleEPNS0_6ModuleEPKvPvmib", load_v19 as *const c_void, c"load an NRO rewritten offline (as the form without the bool)"),
    service!(c"_ZN2nn2ro8FinalizeEv", c"Initialize opened no ldr:ro session", finalize()),
    Entry::new(c"_ZN2nn2ro12UnloadModuleEPNS0_6ModuleE", unload as *const c_void, c"unload an NRO: its fini, then out of the symbol lookups"),
    service!(c"_ZN2nn2ro18RegisterModuleInfoEPNS0_16RegistrationInfoEPKv", c"register an NRR: nothing to check, the host's NROs were collected by its hashes", register(Ptr, *const u8) -> u32),
    service!(c"_ZN2nn2ro20UnregisterModuleInfoEPNS0_16RegistrationInfoE", c"NRRs are not registered", unregister(Ptr)),
];
