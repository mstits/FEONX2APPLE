// SPDX-License-Identifier: MIT
// Link the real encoder against vk_fan.m's deterministic trace device.
// Only callbacks provided by that CPU fixture can be reached in this test.
// The scratch tree contains only the production modules needed by this check.
include!("modules.rs");

use std::ffi::c_char;
use vk_metal::Id;

mod vk_device {
    use super::*;
    unsafe extern "C" {
        static g_dev: Id;
    }
    pub(crate) unsafe fn device() -> Id {
        unsafe { g_dev }
    }
}

mod vk_host {
    use super::*;
    use std::sync::atomic::{AtomicU32, AtomicU64};

    pub(crate) static N_COPY: AtomicU64 = AtomicU64::new(0);
    unsafe extern "C" {
        #[link_name = "g_fan_pipes"]
        pub(crate) safe static FAN_PIPES: AtomicU32;
        #[link_name = "g_n_draw"]
        pub(crate) safe static N_DRAW: AtomicU64;
        #[link_name = "g_done"]
        pub(crate) safe static DONE: AtomicU64;
        pub(crate) fn blit(state: Id, op: u32) -> Id;
        pub(crate) fn end_rp(state: Id, final_pass: i32);
        pub(crate) fn split_submit(state: Id);
        pub(crate) fn wait_done(serial: u64);
        pub(crate) fn end_blit(state: Id);
        pub(crate) fn end_comp(state: Id);
        pub(crate) fn load_rp(state: Id);
        pub(crate) fn reopen_rp(state: Id);
    }
}

unsafe extern "C" {
    fn trace_word(value: u64);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn host_msl_lib(device: Id, _: Id, _: *const c_char, _: *mut Id) -> Id {
    device
}

#[unsafe(no_mangle)]
unsafe extern "C" fn dm_log(_: *const c_char) {
    unsafe { trace_word(0xdead) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn reset_fan() {
    unsafe { vk_encode::teardown() }
}

macro_rules! bridge {
    ($name:ident) => {
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $name(state: Id, command: Id) {
            unsafe { vk_encode::$name(state, command) }
        }
    };
}
bridge!(fan_prepare);
bridge!(fan_indexed);
bridge!(fan_indirect);
bridge!(copy_queries);
