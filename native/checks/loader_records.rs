// Independent view of the fields exercised by the fixture. Keep gaps
// explicit so the engine and Rust implementation are not each other's ABI
// oracle. loader_fixture.sh checks the matching Clang layout.
use std::{
    ffi::{CStr, c_char, c_void},
    mem::offset_of,
    ptr,
    sync::atomic::AtomicI32,
};
type Text = *const c_char;
type Ptr = *mut c_void;

#[cfg(not(reference))]
#[allow(dead_code)]
#[path = "../frame_cap.rs"]
mod frame_cap;
#[cfg(not(reference))]
#[path = "../loader.rs"]
mod loader;
#[cfg(not(reference))]
#[allow(dead_code)]
#[path = "../profile.rs"]
mod profile;

#[repr(C)]
struct Descriptor {
    guest: u32,
    text_size: u32,
    tr_base: *mut u8,
    tr_off: *const u32,
    name: Text,
    image_size: u32,
    thumb_count: u32,
}
#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Symbol {
    name: u32,
    info: u8,
    other: u8,
    section: u16,
    value: usize,
    size: usize,
}

#[repr(C)]
struct Module {
    name: [c_char; 16],
    dir: Text,
    base: *mut u8,
    size: usize,
    guest_size: usize,
    span_slot: *mut u8,
    span_len: usize,
    text_end: usize,
    ro_off: usize,
    data_off: usize,
    key_page_off: usize,
    key_page_size: usize,
    _allocator: [u8; 464 - 104],
    n_ue_cvar: i32,
    _timing: [u8; 2168 - 468],
    n_alias_cut: i32,
    _layout: [u8; 2356 - 2172],
    key_idx: [u32; 4],
    dynamic: Ptr,
    symtab: *const Symbol,
    strtab: Text,
    nsym: u32,
    symh: *mut u32,
    symh_mask: u32,
    init: usize,
    init_array: usize,
    init_arraysz: usize,
    fini: usize,
    nro: i32,
    loaded: AtomicI32,
    alone: i32,
    sha: [u8; 32],
    nro_size: u32,
    pristine: *mut u8,
    pristine_len: usize,
    loads: u32,
    is_arm32: i32,
    guest_base32: u32,
    tr_code_size: u32,
    dyn32: Ptr,
    symtab32: Ptr,
    tr_map: *mut u8,
    tr_map_size: usize,
    tr_off: *mut u32,
    arm32_desc: Descriptor,
}

const _: () = {
    assert!(size_of::<Module>() == 2616 && align_of::<Module>() == 8);
    assert!(offset_of!(Module, symh) == 2408);
    assert!(offset_of!(Module, loaded) == 2460);
    assert!(offset_of!(Module, arm32_desc) == 2576);
    assert!(offset_of!(Module, text_end) == 64 && offset_of!(Module, dynamic) == 2376);
    assert!(size_of::<Symbol>() == 24 && size_of::<Descriptor>() == 40);
};

#[repr(C)]
struct Entry {
    name: Text,
    target: Option<extern "C" fn()>,
    reason: Text,
    alias: Text,
}
// SAFETY: the whole registration table is immutable with static lifetimes.
unsafe impl Sync for Entry {}

impl Entry {
    const fn direct(name: &'static CStr, callback: extern "C" fn(), reason: &'static CStr) -> Self {
        Self {
            name: name.as_ptr(),
            target: Some(callback),
            reason: reason.as_ptr(),
            alias: ptr::null(),
        }
    }
    const fn alias(name: &'static CStr, target: &'static CStr, reason: &'static CStr) -> Self {
        Self {
            name: name.as_ptr(),
            target: None,
            reason: reason.as_ptr(),
            alias: target.as_ptr(),
        }
    }
}
const _: () = assert!(size_of::<Entry>() == 32 && align_of::<Entry>() == 8);

unsafe extern "C" {
    static mut g_mod: *mut Module;
    static mut g_nmod: i32;
    fn dm_check_tables() -> i32;
    fn dm_modules_teardown();
    static __stderrp: Ptr;
    fn vfprintf(stream: Ptr, format: Text, args: Ptr) -> i32;
    fn fputc(ch: i32, stream: Ptr) -> i32;
}

// Apple arm64 puts all anonymous arguments at the incoming stack pointer.
// Forward that va_list without building a frame or consuming any arguments.
core::arch::global_asm!(
    ".globl _dm_log",
    "_dm_log:",
    "mov x1, sp",
    "b {log}",
    log = sym fixture_log,
);
unsafe extern "C" fn fixture_log(format: Text, args: Ptr) {
    // SAFETY: both callers supply a live format and matching variadic values.
    unsafe {
        vfprintf(__stderrp, format, args);
        fputc(10, __stderrp);
        if CStr::from_ptr(format)
            .to_bytes()
            .starts_with(b"[dm] FATAL ")
        {
            std::process::exit(91);
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn dm_gates_teardown() {
    reset_gates();
}
