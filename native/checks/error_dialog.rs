//! Compare the public formatters and Mach-O handlers in independent processes.
//! Only this simulated front end sees the synthetic dialogs.
use std::{
    collections::BTreeMap,
    ffi::{CStr, c_char, c_void},
    sync::atomic::{AtomicUsize, Ordering::Relaxed},
};

type Text = *const c_char;
#[repr(C)]
struct Entry {
    name: Text,
    handler: *const c_void,
    reason: Text,
    alias: Text,
}
unsafe extern "C" {
    static __dso_handle: u8;
    fn getsectiondata(
        header: *const u8,
        segment: Text,
        section: Text,
        size: *mut usize,
    ) -> *const u8;
    fn err_code_of_result(result: u32) -> u64;
    fn err_code_string(out: *mut u8, code: u64);
    fn err_utf8_valid(s: *const u8, len: usize) -> i32;
    fn err_app_dialog(arg: *const u8, title: *mut u8, nt: usize, text: *mut u8, nx: usize);
}

static PHASE: AtomicUsize = AtomicUsize::new(0);
static GUEST: AtomicUsize = AtomicUsize::new(0);
fn step(from: usize, to: usize) {
    assert_eq!(PHASE.swap(to, Relaxed), from);
}

fn sp() -> usize {
    let ptr;
    unsafe { core::arch::asm!("mov {}, sp", out(reg) ptr, options(nostack, nomem)) };
    ptr
}

// Classify the calling stack as guest memory on alternate trials. The actual
// hle_bigstack.c entry must move the applet to its guarded host stack first.
#[unsafe(no_mangle)]
extern "C" fn dm_guest_as_contains(addr: usize) -> i32 {
    i32::from(addr.abs_diff(GUEST.load(Relaxed)) < 65536)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn dm_applet_enter(name: Text) {
    assert_eq!(unsafe { CStr::from_ptr(name) }, c"error");
    assert_eq!(dm_guest_as_contains(sp()), 0);
    step(0, 1);
}
#[unsafe(no_mangle)]
extern "C" fn dm_applet_leave() {
    step(1, 0);
}
#[unsafe(no_mangle)]
extern "C" fn dm_thread_native_wait(entering: i32) {
    if entering == 1 {
        step(1, 2)
    } else {
        step(2, 1)
    }
}
#[unsafe(no_mangle)]
extern "C" fn front_metal_layer() -> *mut c_void {
    std::ptr::dangling_mut()
}
#[unsafe(no_mangle)]
extern "C" fn dm_input_hold(on: i32) {
    if on == 1 { step(2, 3) } else { step(4, 2) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn front_message(title: Text, message: Text) -> i32 {
    step(3, 4);
    unsafe { println!("{:?} {:?}", CStr::from_ptr(title), CStr::from_ptr(message)) };
    1
}

fn main() {
    let mut size = 0;
    let mut handlers = BTreeMap::new();
    // SAFETY: Both builds link exactly the seven error handlers. Use the
    // same section layout and full guest names as the host resolver.
    unsafe {
        let table = getsectiondata(
            &raw const __dso_handle,
            c"__DATA".as_ptr(),
            c"swforce".as_ptr(),
            &mut size,
        )
        .cast::<Entry>();
        assert!(!table.is_null() && table.is_aligned());
        assert_eq!(size, size_of::<[Entry; 7]>());
        for row in std::slice::from_raw_parts(table, 7) {
            assert!(
                !row.name.is_null()
                    && !row.reason.is_null()
                    && !row.handler.is_null()
                    && row.alias.is_null()
            );
            let name = CStr::from_ptr(row.name);
            assert!(
                handlers
                    .insert(name, (row.handler, CStr::from_ptr(row.reason)))
                    .is_none()
            );
        }
    }
    for (name, (_, reason)) in &handlers {
        println!("{name:?} {reason:?}");
    }
    macro_rules! hook {
        ($name:expr, $($ty:ty)?) => {
            unsafe { std::mem::transmute::<*const c_void, unsafe extern "C" fn($($ty)?)>(handlers[$name].0) }
        };
    }
    let result = hook!(c"_ZN2nn3err9ShowErrorENS_6ResultE", u32);
    let code = hook!(c"_ZN2nn3err9ShowErrorENS0_9ErrorCodeE", u64);
    let variant = hook!(
        c"_ZN2nn3err9ShowErrorERKNS0_18ErrorResultVariantE",
        *const u8
    );
    let app = hook!(
        c"_ZN2nn3err20ShowApplicationErrorERKNS0_19ApplicationErrorArgE",
        *const u8
    );
    let versions = [
        hook!(c"_ZN2nn3err40ShowUnacceptableAddOnContentVersionErrorEv",),
        hook!(c"_ZN2nn3err50ShowUnacceptableAddOnContentForUpgradeVersionErrorEv",),
        hook!(c"_ZN2nn3err39ShowUnacceptableApplicationVersionErrorEv",),
    ];
    for i in 0..512usize {
        let r = (i as u32).wrapping_mul(0x9e37_79b9);
        let c = unsafe { err_code_of_result(r) };
        let mut formatted = [0xa5; 18];
        let mut v = [0; 13];
        v[1..5].copy_from_slice(&((i / 2 % 4) as u32).to_le_bytes());
        v[5..].copy_from_slice(&c.to_le_bytes());
        // Misaligned ApplicationErrorArg, including a cut multibyte character,
        // a stray continuation, percent signs and fields with no terminator.
        let mut data = [0u8; 0x1015];
        let arg = &mut data[1..];
        arg[0] = if i % 19 == 1 { 0 } else { 2 };
        arg[8..12].copy_from_slice(&(i as u32 + 1).to_le_bytes());
        let n = r as usize % 0x800;
        arg[0x14..0x14 + n].fill(b'%');
        arg[0x14 + n] = [0, 0x80, 0xc3, b'!'][i / 2 % 4];
        arg[0x814..0x818].copy_from_slice(b"more");
        let (nt, nx) = (i % 35, (r as usize) % 90);
        let (mut title, mut text) = ([0xa5; 36], [0xa5; 91]);
        unsafe {
            err_code_string(formatted.as_mut_ptr().add(1), c);
            let valid = err_utf8_valid(arg.as_ptr().add(0x14), n + 1);
            err_app_dialog(
                arg.as_ptr(),
                title.as_mut_ptr().add(1),
                nt,
                text.as_mut_ptr().add(1),
                nx,
            );
            println!("{i} {c} {formatted:?} {valid} {title:?} {text:?}");
            GUEST.store(if i % 2 == 0 { 0 } else { sp() }, Relaxed);
            result(r);
            code(c);
            variant(v.as_ptr().add(1));
            app(arg.as_ptr());
            versions[i % 3]();
            GUEST.store(0, Relaxed);
        }
        assert_eq!(PHASE.load(Relaxed), 0);
    }
}
