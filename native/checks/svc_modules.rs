//! Use the host loader's actual record and exported module array in both
//! executables. The dispatcher borrows the test image only during exercise().
include!("../loader_abi.rs");

use super::{Layout, PAGE, call, dump, move_stack, query};
use std::{
    fmt::Write,
    sync::atomic::{AtomicBool, AtomicUsize},
};

const _: () = {
    assert!(offset_of!(Module, key_page_size) == 96);
    assert!(offset_of!(Module, patch_off) == 2272);
    assert!(offset_of!(Module, file_image_len) == 2288);
    assert!(offset_of!(Module, back_off) == 2304);
    assert!(offset_of!(Module, loaded) == 2460 && size_of::<Module>() == 2616);
};

const LENGTH: usize = 256 * 1024;
#[repr(align(16384))]
struct Backing([u8; LENGTH]);
static mut BYTES: Backing = Backing([0; LENGTH]);
// SAFETY: Module contains only integer, atomic integer and raw pointer fields.
static mut IMAGE: Module = unsafe { std::mem::zeroed() };
static GUEST: AtomicUsize = AtomicUsize::new(0);
static FAIL_VIEW: AtomicBool = AtomicBool::new(false);
static VIEWS: AtomicI32 = AtomicI32::new(0);

pub(super) fn initialize(header: &str) {
    // Check the pinned header independently of the Rust layout assertions.
    // Clang prints one offset, a vertical bar and the field on each line.
    let record = header
        .split("*** Dumping AST Record Layout")
        .find(|block| block.lines().any(|line| line.ends_with(" key_page_size")))
        .expect("no module_t in the pinned header");
    for (name, offset) in [
        ("base", offset_of!(Module, base)),
        ("size", offset_of!(Module, size)),
        ("text_end", offset_of!(Module, text_end)),
        ("ro_off", offset_of!(Module, ro_off)),
        ("data_off", offset_of!(Module, data_off)),
        ("key_page_off", offset_of!(Module, key_page_off)),
        ("key_page_size", offset_of!(Module, key_page_size)),
        ("patch_off", offset_of!(Module, patch_off)),
        ("file_image_len", offset_of!(Module, file_image_len)),
        ("patch_len", offset_of!(Module, patch_len)),
        ("back_off", offset_of!(Module, back_off)),
        ("back_len", offset_of!(Module, back_len)),
        ("loaded", offset_of!(Module, loaded)),
    ] {
        let actual = record.lines().find_map(|line| {
            let (at, field) = line.split_once('|')?;
            if field.split_whitespace().last()? != name {
                return None;
            }
            at.trim().parse::<usize>().ok()
        });
        assert_eq!(actual, Some(offset), "module_t.{name}");
    }
    assert!(record.contains(&format!("[sizeof={},", size_of::<Module>())));
    // SAFETY: publish the process-lifetime fixture before the first SVC.
    unsafe { g_mod = &raw mut IMAGE };
}

#[unsafe(no_mangle)]
extern "C" fn module_of(address: *const c_void) -> Ptr {
    // SAFETY: the image is published on the main thread before use. It
    // stays in place, and no worker edits the module directory.
    unsafe {
        if g_nmod != 0 {
            let base = (*g_mod).base.addr();
            let start = base.wrapping_add_signed((*g_mod).patch_off as isize);
            if (start..base + (*g_mod).size).contains(&address.addr()) {
                return g_mod.cast();
            }
        }
    }
    ptr::null_mut()
}

#[unsafe(no_mangle)]
static dm_exl_process_handle: u32 = 0xffff_8001;
#[unsafe(no_mangle)]
extern "C" fn dm_exl_rtld_base() -> usize {
    0x10000
}
#[unsafe(no_mangle)]
extern "C" fn dm_exl_rtld_size() -> usize {
    3 * PAGE
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_exl_rtld_query(
    address: usize,
    base: *mut usize,
    size: *mut usize,
    state: *mut usize,
    perm: *mut usize,
) -> i32 {
    if !(0x10000..0x13000).contains(&address) {
        return 0;
    }
    // SAFETY: the query passes separate writable output slots.
    unsafe {
        base.write(0x10000);
        size.write(3 * PAGE);
        state.write(3);
        perm.write(5);
    }
    1
}

#[unsafe(no_mangle)]
extern "C" fn dm_exl_view_source_ok(src: usize, size: usize) -> i32 {
    i32::from(src == unsafe { IMAGE.base.addr() } && size == PAGE)
}
#[unsafe(no_mangle)]
extern "C" fn dm_exl_code_prepare(src: usize) {
    assert_eq!(src, unsafe { IMAGE.base.addr() });
}
#[unsafe(no_mangle)]
extern "C" fn dm_exl_view_add(dst: usize, src: usize, size: usize) -> i32 {
    assert_eq!(dst, GUEST.load(SeqCst));
    assert_eq!(dm_exl_view_source_ok(src, size), 1);
    if FAIL_VIEW.load(SeqCst) {
        return -1;
    }
    VIEWS.fetch_add(1, SeqCst);
    0
}
#[unsafe(no_mangle)]
extern "C" fn dm_exl_view_remove(dst: usize, src: usize, size: usize) -> i32 {
    assert_eq!(dst, GUEST.load(SeqCst));
    assert_eq!(dm_exl_view_source_ok(src, size), 1);
    assert_eq!(VIEWS.fetch_sub(1, SeqCst), 1);
    0
}

unsafe extern "C" {
    fn svc_nro_deactivate(module: Ptr) -> i32;
}

pub(super) fn exercise(layout: &Layout, trace: &mut String) {
    let Layout { guest, stack, .. } = *layout;
    GUEST.store(guest, SeqCst);
    // SAFETY: all callers that could alter the layout have joined. The
    // backing is writable, page aligned, and contains the entire image
    // including its patch areas. No Rust reference spans a dispatcher call.
    let bytes = unsafe { (&raw mut BYTES.0).cast::<u8>() };
    let base = unsafe { bytes.add(0x4000) };
    let b = base.expose_provenance();
    let image = &raw mut IMAGE;
    unsafe {
        (*image).base = base;
        (*image).size = LENGTH - 0x4000;
        (*image).text_end = 0x5000;
        (*image).ro_off = 0x6000;
        (*image).data_off = 0x7000;
        (*image).patch_off = -0x4000;
        (*image).patch_len = 0x4000;
        (*image).file_image_len = 0x18000;
        (*image).key_page_off = 0x14000;
        (*image).key_page_size = 0x4000;
        (*image).back_off = 0x38000;
        (*image).back_len = 0x4000;
        (*image).loaded.store(1, SeqCst);
        g_nmod = 1;
    }
    for offset in (0..LENGTH).step_by(PAGE) {
        dump(trace, bytes.addr() + offset, b);
    }
    writeln!(trace, " used={:x}", super::info(7)).unwrap();
    assert_eq!(move_stack(true, stack, b + 0x8000, PAGE), 0);
    assert_eq!(unsafe { svc_nro_deactivate(image.cast()) }, 0);
    assert_eq!(move_stack(false, stack, b + 0x8000, PAGE), 0);
    for offset in [0x14000, 0x7000] {
        assert_eq!(move_stack(true, stack, b + offset, PAGE), super::BAD);
    }
    assert_ne!(unsafe { svc_nro_deactivate(image.cast()) }, 0);
    assert_eq!(unsafe { (*image).loaded.load(SeqCst) }, 0);
    assert_eq!(query(b).state, 0);
    unsafe { (*image).loaded.store(1, SeqCst) };
    let handle = dm_exl_process_handle as usize;
    FAIL_VIEW.store(true, SeqCst);
    assert_eq!(call(0x74, guest, handle, b, PAGE), 0xce01);
    FAIL_VIEW.store(false, SeqCst);
    assert_eq!(call(0x74, guest, handle, b, PAGE), 0);
    assert_eq!(VIEWS.load(SeqCst), 1);
    assert_eq!(query(guest).state, 15);
    assert_eq!(query(b).perm, 5);
    assert_eq!(call(0x75, guest, handle, b, PAGE), 0);
    assert_eq!(VIEWS.load(SeqCst), 0);
    unsafe { g_nmod = 0 };
}
