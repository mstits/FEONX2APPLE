// SPDX-License-Identifier: MIT
//! Harness for the pin's title-independent Vulkan GPU tests. Expose the
//! actual queue and counters to their assertions. There is one test thread
//! and no suspend coordinator, presentation layer or application window.
use std::{
    ffi::{CStr, CString, c_char},
    ptr::null_mut,
    sync::OnceLock,
};
use vk_metal::*;

#[link(name = "Metal", kind = "framework")]
unsafe extern "C" {
    fn MTLCreateSystemDefaultDevice() -> Id;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mtl_device_classic() -> Id {
    static DEVICE: OnceLock<usize> = OnceLock::new();
    *DEVICE.get_or_init(|| {
        let d = unsafe { MTLCreateSystemDefaultDevice() };
        assert!(!d.is_null(), "Missing Metal device");
        d as usize
    }) as Id
}
#[unsafe(no_mangle)]
unsafe extern "C" fn test_device() -> Id {
    vk_device::device()
}
#[unsafe(no_mangle)]
unsafe extern "C" fn test_queue() -> Id {
    vk_device::queue()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn host_msl_lib(device: Id, _: Id, name: *const c_char, error: *mut Id) -> Id {
    unsafe {
        let source = match CStr::from_ptr(name).to_bytes() {
            b"vk_fan" => include_str!("vk_fan.metal"),
            b"clear" => include_str!("clear.metal"),
            other => panic!("Unexpected library {other:?}"),
        };
        let source = CString::new(source).unwrap();
        let library = msg!(device, "newLibraryWithSource:options:error:" => Id,
                         string(&source) => Id, null_mut() => Id, error => *mut Id);
        assert!(!library.is_null());
        autorelease(library)
    }
}

#[unsafe(no_mangle)]
extern "C" fn dm_gfx_enter() {}
#[unsafe(no_mangle)]
extern "C" fn dm_gfx_leave() {}
#[unsafe(no_mangle)]
extern "C" fn dm_teardown_is_parking() -> i32 {
    0
}
#[unsafe(no_mangle)]
extern "C" fn dm_teardown_check_current_thread() {
    panic!("Unexpected guest teardown during GPU test")
}
#[unsafe(no_mangle)]
extern "C" fn mtl_depth_bounds_hw() -> i32 {
    0
}
#[unsafe(no_mangle)]
extern "C" fn dm_sdk_ounce() -> i32 {
    0
}
#[unsafe(no_mangle)]
extern "C" fn dm_vi_docked_res(_: Id, _: Id) -> i32 {
    0
}

// Linking the registration table also pulls in the window-system and
// SPIRV-Cross imports. These test programs pass Metal functions directly
// and never present to a window. Fail if they cross either boundary.
macro_rules! outside {
    ($(fn $name:ident($($arg:ty),*) $(-> $ret:ty)?;)*) => {$(
        #[unsafe(no_mangle)]
        extern "C" fn $name($(_: $arg),*) $(-> $ret)? {
            panic!("offscreen test unexpectedly called {}",stringify!($name))
        }
    )*};
}
outside! {
    fn dm_guest_frame_tick();
    fn feo_vk_cross(Id,*const u32,usize,*mut u8) -> bool;
    fn mtl_ext_tex(Id) -> u64;
    fn mtl_ext_tex_release(u64);
    fn mtl_fps_target()->i32;
    fn mtl_link_active()->i32;
    fn mtl_link_silent()->i32;
    fn mtl_link_wait_tick(i32,u64)->i32;
    fn mtl_present_ext(u64,f64,Id,u64,*const i32,i32)->u64;
    fn mtl_present_texture_ready(u64,u64)->i32;
    fn mtl_present_wait(u64);
    fn mtl_present_wait_timeout(u64,u64)->i32;
}
